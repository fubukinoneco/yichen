import {
  AlertTriangle,
  ArrowLeft,
  ArrowRight,
  Ban,
  BookOpenText,
  BrainCircuit,
  ClipboardCheck,
  Database,
  Eraser,
  ExternalLink,
  Eye,
  FileKey2,
  FolderSearch,
  FolderTree,
  Globe2,
  House,
  ImagePlus,
  ListRestart,
  ListTodo,
  LoaderCircle,
  Play,
  Plus,
  RefreshCw,
  RotateCcw,
  Save,
  Settings2,
  TimerReset,
  Trash2,
  Workflow,
  X,
} from "lucide-react";
import {
  Fragment,
  memo,
  type ReactNode,
  useCallback,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
} from "react";

import type {
  ActivityObjectRef,
  LlmToolboxRouteCatalogEntry,
  ResourceControlPlaneDetail,
  ResourceControlPlaneSummary,
  ResourceIndexArtifactDocument,
  ResourceIndexArtifactRef,
  ResourceIndexBoundaryReviewEntry,
  ResourceIndexClassificationDefinition,
  ResourceIndexClassificationOverridePatch,
  ResourceIndexCustomFieldDefinition,
  ResourceIndexCustomFieldFormat,
  ResourceIndexExecutionBindingLoadResult,
  ResourceIndexFactOverridePatch,
  ResourceIndexFactPatchRequest,
  ResourceIndexFactPatchResult,
  ResourceIndexFactProvenance,
  ResourceIndexFactSnapshot,
  ResourceIndexFieldValue,
  ResourceIndexModelBindingIntent,
  ResourceIndexPipelineCatalog,
  ResourceIndexPipelineFieldContract,
  ResourceIndexPipelineJsonObjectPropertyContract,
  ResourceIndexReviewFactFieldContractView,
  ResourceIndexReviewLoadResult,
  ResourceIndexReviewRefillRequest,
  ResourceIndexReviewRefillResult,
  ResourceIndexReviewSearchDiagnostics,
  ResourceIndexReviewUnitSaveDecision,
  ResourceIndexReviewUnitView,
  ResourceIndexScheme,
  ResourceIndexSchemeSaveRequest,
  ResourceIndexStageExecutionMode,
  ResourceIndexView,
  ResourceManagerCredentialAcquireRequest,
  ResourceManagerForceUpdateSelection,
  ResourceManagerIndexBatchActivity,
  ResourceManagerIndexResult,
  ResourceManagerObsoleteFieldCleanupSelection,
  ResourceManagerRemoveMissingRequest,
  ResourceManagerResourceInfo,
  ResourceManagerScanReport,
  ResourceManagerScanScope,
  ResourceManagerSnapshot,
  ResourceManagerStage2ItemAdmission,
  ResourceReviewInvalidEntry,
  ResourceStage1CandidateValue,
  ResourceStage1ClassificationDecision,
  ResourceStage1DirectPromptCatalog,
  ResourceStage1DirectPromptTemplate,
  ResourceStage1DirectPromptTemplateEdit,
  ResourceStage1FieldDecisionKind,
  ResourceStage1IdentityDecision,
  ResourceStage1PendingResource,
  ResourceStage1ReviewProjection,
  ResourceStage1ReviewUnitSaveDecision,
  ResourceStage1ReviewUnitView,
  ResourceStage1StructureDecision,
  ResourceStage1StructureReviewProjection,
  ResourceTaskProjection,
  Stage1WorkflowPresentation,
  SystemFilePickerRequest,
} from "../../../../../.tmp/yichen-contracts/index.js";
import { runtimeErrorText } from "../../core/runtime-error-text.js";
import { effectAttributes } from "../../design/effects.js";
import { publishNotification } from "../../notifications/notification-center.js";
import { DesktopRuntimeError } from "../../platform/ipc-client.js";
import {
  type ResourceIndexActivityStore,
  type ResourceIndexActivityStoreSnapshot,
  resourceIndexActivityIsLive,
  resourceIndexActivityNotice,
  resourceIndexActivityStoreFor,
  resourceIndexActivityTerminalStatus,
} from "../../platform/resource-index-activity-store.js";
import {
  type ResourceManagerIndexRunProgress,
  type ResourceManagerItemIconChange,
  type ResourceManagerLogicIndexTargetResult,
  type ResourceManagerRuntimePort,
  type ResourceManagerStage1IndexRequest,
  type ResourceManagerStage1PackageSelection,
  type ResourceManagerStage1StructureContinuation,
  type ResourceManagerStage1StructureLoadResult,
  type ResourceManagerStage1StructureNode,
  type ResourceManagerStage1StructureReplaceResult,
  type ResourceManagerStage2PackageSelection,
  resourceManagerRuntime,
} from "../../platform/resource-manager-runtime.js";
import {
  releaseSystemFileReferences,
  selectSystemFiles,
} from "../../tools/system-file-picker.js";
import {
  type ExternalComponentOpenPort,
  type ExternalIndexTarget,
  ExternalIndexView,
} from "./external-index-view.js";
import {
  ExternalResourceOverviewTable,
  type ExternalResourceReadStatus,
} from "./external-resource-tables.js";
import {
  type LocalResourceRowStatus,
  localOverviewDiskFolder,
  localOverviewFolderLabels,
  localResourceRowStatus,
} from "./local-resource-catalog-presentation.js";
import {
  type LocalResourceCatalog,
  type LocalResourceCatalogStore,
  type LocalResourceCatalogStoreSnapshot,
  localResourceCatalogStoreFor,
  settledIndexCatalogVersion,
} from "./local-resource-catalog-store.js";
import { IndexCatalogVersion } from "./index-workspace/catalog-change.js";
import { useResourceTablePages, WorkListPager } from "./index-workspace/work-list-controls.js";
import { ResourceTable, resourceTableColumns } from "./resource-table.js";
import {
  type LocalResourceOverviewPackage,
  LocalResourceOverviewTable,
} from "./local-resource-overview-table.js";
import { resourceActivitySelection } from "./resource-activity-selection.js";
import {
  contentCellText,
  contentIndexTargetKey,
  contentSummaryField,
  contentTags,
  contentTitle,
  contentUncertainty,
  type ContentIndexAttempt,
  type ContentIndexDefinition,
  type ContentIndexTarget,
  type ContentIndexValue,
  type ContentIndexView,
  type ResourceContentIndexPort,
} from "./resource-content-index-model.js";
import { indexMaterialCount, isIndexSnapshotReference } from "./resource-content-snapshots.js";
import { informationSourcesText, webUrl } from "./resource-content-source-text.js";
import { finishedTask, useResourceContentIndex } from "./resource-content-index-state.js";
import { classificationLines, ResourceContentCatalogTable, ResourceContentReviewTable } from "./resource-content-index-view.js";
import { ResourceContentIndexSettings } from "./resource-content-index-settings.js";
import { IndexConfirmation, type IndexedSelectionRow } from "./resource-content-index-confirmation.js";
import { ResourceContentItemDetails, type ItemLocalFacts } from "./resource-content-item-details.js";
import { layoutResourceDag } from "./resource-dag-layout.js";
import {
  ResourceItemIcon,
  resourceItemIconDescriptor,
} from "./resource-item-icon.js";
import { ResourceKnowledgePage } from "./resource-knowledge-page.js";
import { ResourceDatabasePage } from "./resource-database-page.js";
import {
  resourceCatalogWithLocalProjection,
  resourceLocalDetailIdentityKey,
  resourceLocalDetailSessionAccepts,
} from "./resource-local-detail-session.js";
import { ResourceLogicManagerPage } from "./resource-logic-tree.js";
import { useResourceLogicStore } from "./resource-logic-store.js";
import { ResourcePipelineView } from "./resource-pipeline-view.js";
import {
  resourceItemSelectionKey,
  resourceManagerContentItemSelected,
  resourceManagerNextItemSelection,
  resourceManagerNextPackageSelection,
  resourceManagerSelectedContentItems,
} from "./resource-selection.js";
import { ResourceStage2ReviewSheetController } from "./resource-stage2-review-sheet-controller.js";
import {
  type ResourceStage2SettingsSnapshot,
  ResourceStage2SettingsView,
} from "./resource-stage2-settings-view.js";
import {
  RESOURCE_FACT_INDEX_DISABLED_REASON,
  RESOURCE_INFORMATION_INDEX_DISABLED_REASON,
  RESOURCE_KNOWLEDGE_INDEX_DISABLED_REASON,
} from "./resource-index-availability.js";
import { createResourceUseCoordinator } from "./resource-use-coordinator.js";
import { ResourceFullTextDialog } from "./resource-full-text-dialog.js";
import { ResourceDetailResumeButton, useResourceDetailHandoff } from "./resource-detail-handoff.js";

export {
  resourceItemSelectionKey,
  resourceManagerNextItemSelection,
  resourceManagerNextPackageSelection,
} from "./resource-selection.js";

type ResourceManagerAction =
  | "load"
  | "credential"
  | "scan"
  | "refresh"
  | "remove_missing"
  | "cleanup_obsolete"
  | "invalid_credential"
  | "automatic"
  | "index"
  | "pipeline"
  | "scheme"
  | "fact_patch"
  | "fact_rerun"
  | "information_index"
  | "stage2_prompt_save"
  | "review_refill"
  | "review_save"
  | "candidate_reject"
  | "review_quarantine"
  | "binding_save";
type ResourceManagerPickerAction = "scan";
type ResourceManagerRefreshTrigger = "manual" | "automatic";
type ResourceManagerGlobalConfirmationAction =
  | "refresh"
  | "structure"
  | "remove_missing";
type ResourceManagerPage = "table" | "review" | "settings" | "pipeline";
type ResourceManagerPrimaryPage =
  | "overview"
  | "local"
  | "external"
  | "database"
  | "knowledgeBase";
type ResourceManagerOverviewPage = "index" | "logic";
type ResourceManagerLocalPage = "table" | "settings" | "review";
type ResourceIndexSettingsWorkspacePage = Extract<
  ResourceManagerPage,
  "settings" | "pipeline"
>;
export type ResourceIndexWorkspaceStage = "facts" | "information" | "knowledge";
type ResourceIndexSettingsStage = ResourceIndexWorkspaceStage;
type ResourceIndexReviewStage = Exclude<
  ResourceIndexWorkspaceStage,
  "knowledge"
>;

export const RESOURCE_INDEX_STAGE_NAV_ITEMS: ReadonlyArray<
  Readonly<{
    id: ResourceIndexWorkspaceStage;
    stepLabel: string;
    name: string;
    settingsState: "connected" | "reserved";
    reviewState: "connected" | "reserved";
  }>
> = [
  {
    id: "facts",
    stepLabel: "第一阶段",
    name: "事实索引",
    settingsState: "connected",
    reviewState: "connected",
  },
  {
    id: "information",
    stepLabel: "第二阶段",
    name: "信息索引",
    settingsState: "connected",
    reviewState: "connected",
  },
  {
    id: "knowledge",
    stepLabel: "独立流程",
    name: "数据库索引",
    settingsState: "reserved",
    reviewState: "reserved",
  },
];

function resourceIndexStageDefinition(stage: ResourceIndexWorkspaceStage) {
  const definition = RESOURCE_INDEX_STAGE_NAV_ITEMS.find(
    (item) => item.id === stage,
  );
  if (definition === undefined) {
    throw new Error(`resource.index_stage_definition_missing:${stage}`);
  }
  return definition;
}

export function ResourceIndexStageNavigation({
  stage,
  label,
  surface,
  onStageChange,
}: Readonly<{
  stage: ResourceIndexWorkspaceStage;
  label: string;
  surface: "settings" | "review";
  onStageChange: (stage: ResourceIndexWorkspaceStage) => void;
}>) {
  const visibleItems = RESOURCE_INDEX_STAGE_NAV_ITEMS.filter(
    (item) => item.id === "facts" || item.id === "information",
  );
  return (
    <nav className="resource-index-stage-tabs" aria-label={label}>
      {visibleItems.map((item) => (
        <button
          key={item.id}
          type="button"
          aria-current={stage === item.id ? "page" : undefined}
          data-stage={item.id}
          data-stage-state={
            surface === "settings" ? item.settingsState : item.reviewState
          }
          onClick={() => onStageChange(item.id)}
          {...effectAttributes("press_feedback")}
        >
          <span>{item.stepLabel}</span>
          <small>{item.name}</small>
        </button>
      ))}
    </nav>
  );
}

export function ResourceIndexStageUnavailablePanel({
  stage,
  surface,
}: Readonly<{
  stage: Exclude<ResourceIndexWorkspaceStage, "facts">;
  surface: "settings" | "review";
}>) {
  const definition = resourceIndexStageDefinition(stage);
  const title = `${definition.stepLabel}${
    definition.stepLabel === definition.name ? "" : ` · ${definition.name}`
  }`;
  return (
    <section
      className="resource-index-stage-placeholder"
      data-stage={stage}
      data-stage-availability="not-enabled"
      data-stage-extension-slot={`resource-index.${stage}.${surface}.v1`}
      aria-labelledby={`resource-index-${surface}-${stage}-title`}
    >
      <div className="resource-index-stage-placeholder__heading">
        <strong id={`resource-index-${surface}-${stage}-title`}>{title}</strong>
        <span>准备中 · 未启用</span>
      </div>
      <p>
        {surface === "settings"
          ? "该阶段尚未接入可保存的运行配置；当前页面不会创建任务或改写既有索引。"
          : "该阶段尚未接入审核队列；当前页面不会把任何资源标记为已审核。"}
      </p>
    </section>
  );
}

export function ResourceIndexSettingsWorkspace({
  activePage,
  settingsPage,
  pipelinePage,
}: Readonly<{
  activePage: ResourceIndexSettingsWorkspacePage;
  settingsPage: ReactNode;
  pipelinePage: ReactNode;
}>) {
  return (
    <div
      className="resource-manager__settings-workspace"
      data-active-page={activePage}
    >
      <div
        className="resource-manager__settings-workspace-page"
        data-settings-workspace-page="settings"
        hidden={activePage !== "settings"}
      >
        {settingsPage}
      </div>
      <div
        className="resource-manager__settings-workspace-page"
        data-settings-workspace-page="pipeline"
        hidden={activePage !== "pipeline"}
      >
        {pipelinePage}
      </div>
    </div>
  );
}

type ResourceCatalogView = LocalResourceCatalog;
type ResourceCatalogUpdate = Omit<
  LocalResourceCatalog,
  "databasePublishedAtUnixMs" | "credentialReadPending"
> &
  Partial<
    Pick<
      LocalResourceCatalog,
      "databasePublishedAtUnixMs" | "credentialReadPending"
    >
  >;

type ResourceDetailTarget = Readonly<{
  entryId: string;
  itemId: string | null;
  reviewUnitId?: string | null;
  original?: boolean;
}>;

type InformationIndexSelection = IndexedSelectionRow & Readonly<{
  target: ContentIndexTarget;
  force: boolean | null;
  credentialRevision: number | null;
}>;

type LocalIndexConfirmation =
  | Readonly<{ kind: "structure"; catalog: ResourceCatalogView; selected: ReadonlySet<string>; indexed: readonly IndexedSelectionRow[] }>
  | Readonly<{ kind: "information"; rows: readonly InformationIndexSelection[] }>;

const LOCAL_INDEX_SELECTION_LIMIT = 512;

type InvalidCredentialResolutionTarget = Readonly<{
  entryId: string;
  action: "delete" | "replace_empty";
}>;

type ResourceReviewInvalidEntryWithQuarantineState =
  ResourceReviewInvalidEntry &
    Readonly<{
      quarantine_blocked_reason?: "publication_uncertain" | null;
    }>;

function resourceReviewQuarantineBlockedReason(
  entry: ResourceReviewInvalidEntry,
): "publication_uncertain" | null {
  return (
    (entry as ResourceReviewInvalidEntryWithQuarantineState)
      .quarantine_blocked_reason ?? null
  );
}

type ResourceManagerResourceItem = ResourceManagerResourceInfo["items"][number];
type ResourceManagerItemUserMetadataView = Readonly<{
  display_name: string | null;
  tags: readonly string[];
}>;

function resourceItemUserMetadata(
  resource: ResourceManagerResourceInfo,
  itemId: string,
): ResourceManagerItemUserMetadataView | null {
  const metadata = resource.user_metadata_by_item_id?.[itemId] as
    | ResourceManagerItemUserMetadataView
    | undefined;
  return metadata ?? null;
}

type ResourceManagerItemInformationPreviewView = NonNullable<
  ResourceManagerResourceInfo["information_preview_by_item_id"][string]
>;
type ResourceManagerQuotedSourcePreviewView = NonNullable<
  ResourceManagerItemInformationPreviewView["comment"]
>;

function resourceItemInformationPreview(
  resource: ResourceManagerResourceInfo,
  itemId: string,
): ResourceManagerItemInformationPreviewView | null {
  return resource.information_preview_by_item_id?.[itemId] ?? null;
}

function quotedSourcePreviewText(
  preview: ResourceManagerQuotedSourcePreviewView | null,
  authorLabel: "评论作者" | "学术评价作者",
): string {
  if (preview === null) return "";
  return [
    preview.title.trim() === "" ? null : `标题：${preview.title.trim()}`,
    preview.author?.trim() ? `${authorLabel}：${preview.author.trim()}` : null,
    preview.full_text.trim() === ""
      ? null
      : `正文预览：${preview.full_text.trim()}`,
  ]
    .filter((value): value is string => value !== null)
    .join("；");
}

export function resourceManagerItemDisplayName(
  resource: ResourceManagerResourceInfo,
  item: ResourceManagerResourceItem,
): string {
  return (
    resourceItemUserMetadata(resource, item.item_id)?.display_name?.trim() ||
    resourceItemIdentity(resource, item).displayName
  );
}
type ResourceIndexReviewFactUnitView = Extract<
  ResourceIndexReviewUnitView,
  { kind: "fact" }
>;
type ResourceIndexReviewBoundaryUnitView = Extract<
  ResourceIndexReviewUnitView,
  { kind: "boundary" }
>;
type ResourceStage1ReviewUnitWithBinding = ResourceStage1ReviewUnitView;
type ResourceStage1ReviewProjectionView = ResourceStage1ReviewProjection;
type ResourceStage1StructureReviewProjectionView =
  ResourceStage1StructureReviewProjection;
type ResourceIndexReviewLoadResultView = ResourceIndexReviewLoadResult;
type ResourceStage1ReviewUnitSaveDecisionView =
  ResourceStage1ReviewUnitSaveDecision;
type ResourceStage1DirectIdentityMode =
  | "use_research"
  | "use_verification"
  | "replace"
  | "uncertain"
  | "exception"
  | "unresolved"
  | "reject";
type ResourceStage1DirectClassificationMode = ResourceStage1DirectIdentityMode;
type ResourceStage1DirectFieldMode =
  | ResourceStage1DirectIdentityMode
  | "not_available";
type ResourceStage1DirectValueDraft = Readonly<{
  mode: ResourceStage1DirectFieldMode;
  replacement: string;
}>;
type ResourceStage1DirectUnitDraft = Readonly<{
  rejected: boolean;
  identity: ResourceStage1DirectValueDraft;
  classification: ResourceStage1DirectValueDraft;
  fields: Readonly<Record<string, ResourceStage1DirectValueDraft>>;
}>;
type ResourceStage1DirectReviewDraft = ReadonlyMap<
  string,
  ResourceStage1DirectUnitDraft
>;
type ResourceStage1StructureCandidateMode =
  | "undecided"
  | "keep"
  | "replace"
  | "exclude";
type ResourceStage1StructureCandidateDraft = Readonly<{
  mode: ResourceStage1StructureCandidateMode;
  replacement: string;
}>;
type ResourceStage1StructureAdditionDraft = Readonly<{
  decisionLocalKey: string;
  value: string;
}>;
type ResourceStage1StructureReviewDraftItem = Readonly<{
  candidates: Readonly<Record<string, ResourceStage1StructureCandidateDraft>>;
  additions: readonly ResourceStage1StructureAdditionDraft[];
}>;
type ResourceStage1StructureReviewDraft = ReadonlyMap<
  string,
  ResourceStage1StructureReviewDraftItem
>;
type ResourceIndexReviewTableBoundaryRow = Readonly<{
  kind: "boundary";
  unit: ResourceIndexReviewBoundaryUnitView;
  review: ResourceIndexBoundaryReviewEntry;
  rowIndex: number;
  rowCount: number;
  requiresInput: boolean;
}>;
type ResourceIndexReviewTableFactRow = Readonly<{
  kind: "fact";
  unit: ResourceIndexReviewFactUnitView;
  resource: ResourceManagerResourceInfo;
  item: ResourceManagerResourceItem;
  identity: ResourceItemIdentity;
  rowIndex: number;
  rowCount: number;
  containment: string;
  containmentRowSpan: number;
  facts: readonly ResourceIndexReviewFieldSummary[];
  classification: string | null;
  legacyClassification: boolean;
  requiresInput: boolean;
  unitHeld: boolean;
}>;
type ResourceIndexReviewTablePackageFactRow = Readonly<{
  kind: "package_fact";
  unit: ResourceIndexReviewFactUnitView;
  resource: ResourceManagerResourceInfo;
  rowIndex: number;
  rowCount: number;
  facts: readonly ResourceIndexReviewFieldSummary[];
  requiresInput: boolean;
  unitHeld: boolean;
}>;
type ResourceIndexReviewTableRow =
  | ResourceIndexReviewTableBoundaryRow
  | ResourceIndexReviewTablePackageFactRow
  | ResourceIndexReviewTableFactRow;

type ResourceIndexReviewFieldSummary = Readonly<{
  fieldId: string;
  displayName: string;
  cardinality: ResourceIndexReviewFactFieldContractView["cardinality"];
  status: string;
  value: string;
  editorValue: string;
  requiresInput: boolean;
  notAvailableAllowed: boolean;
}>;

type ResourceItemIdentity = Readonly<{
  sourceNames: readonly string[];
  originRegions: readonly string[];
  officialOriginalNames: readonly string[];
  translatedNames: readonly string[];
  chineseNames: readonly string[];
  englishNames: readonly string[];
  aliases: readonly string[];
  editionIdentifiers: readonly string[];
  displayName: string;
}>;

type ResourceFactFieldDefinition = Readonly<{
  field_id: string;
  display_name: string;
  not_available_allowed?: boolean;
  cardinality?: ResourceIndexReviewFactFieldContractView["cardinality"];
  value_type?: ResourceIndexReviewFactFieldContractView["value_type"];
  minimum_values?: number;
  maximum_values?: number;
  format?: ResourceIndexCustomFieldFormat;
}>;

type ResourceFactFieldCardinality =
  ResourceIndexReviewFactFieldContractView["cardinality"];

const MULTIPLE_RESOURCE_FACT_FIELD_IDS = new Set([
  "identity.translated_titles",
  "identity.short_or_former_titles",
  "identity.responsible_entities",
  "identity.parent_works",
  "identity.stable_identifiers",
]);

const RESOURCE_INDEX_REVIEW_FIELD_ORDER = [
  "identity.original_title",
  "identity.translated_titles",
  "identity.short_or_former_titles",
  "identity.responsible_entities",
  "identity.edition_or_version",
  "identity.release_time",
  "identity.parent_works",
  "identity.stable_identifiers",
] as const;

function resourceFactFieldCardinality(
  definition: Pick<ResourceFactFieldDefinition, "field_id"> &
    Partial<ResourceFactFieldDefinition>,
): ResourceFactFieldCardinality {
  if (definition.cardinality !== undefined) return definition.cardinality;
  if (
    definition.format === "term_list" ||
    definition.format === "multi_choice"
  ) {
    return "multiple";
  }
  return MULTIPLE_RESOURCE_FACT_FIELD_IDS.has(definition.field_id)
    ? "multiple"
    : "single";
}

function resourceIndexReviewFieldIsVisible(fieldId: string): boolean {
  return (
    fieldId !== "fact.resource_type" && fieldId !== "identity.original_title"
  );
}

function resourceIndexReviewUnitFieldCardinality(
  unit: ResourceIndexReviewFactUnitView,
  fieldId: string,
): ResourceFactFieldCardinality {
  const contract = unit.frozen_schema?.field_contracts.find(
    (candidate) => candidate.field_id === fieldId,
  );
  return resourceFactFieldCardinality(contract ?? { field_id: fieldId });
}

const BUILTIN_RESOURCE_FACT_FIELD_DEFINITIONS: readonly ResourceFactFieldDefinition[] =
  [
    {
      field_id: "identity.original_title",
      display_name: "原名",
      value_type: "text",
      cardinality: "single",
      minimum_values: 1,
      maximum_values: 1,
    },
    {
      field_id: "identity.translated_titles",
      display_name: "官方、民间正式翻译名（多语言）",
      value_type: "json_object",
      cardinality: "multiple",
      minimum_values: 0,
      maximum_values: 32,
    },
    {
      field_id: "identity.short_or_former_titles",
      display_name: "简称、旧称",
      value_type: "json_object",
      cardinality: "multiple",
      minimum_values: 0,
      maximum_values: 32,
    },
    {
      field_id: "identity.responsible_entities",
      display_name: "创作者、责任主体及角色",
      value_type: "json_object",
      cardinality: "multiple",
      minimum_values: 1,
      maximum_values: 32,
    },
    {
      field_id: "identity.edition_or_version",
      display_name: "版本、版次或发行版本",
      value_type: "text",
      cardinality: "single",
      minimum_values: 0,
      maximum_values: 1,
    },
    {
      field_id: "identity.release_time",
      display_name: "发行、出版或公开时间",
      value_type: "text",
      cardinality: "single",
      minimum_values: 0,
      maximum_values: 1,
    },
    {
      field_id: "identity.parent_works",
      display_name: "所属作品、系列或企划",
      value_type: "json_object",
      cardinality: "multiple",
      minimum_values: 0,
      maximum_values: 32,
    },
    {
      field_id: "identity.stable_identifiers",
      display_name: "稳定公开标识",
      value_type: "json_object",
      cardinality: "multiple",
      minimum_values: 0,
      maximum_values: 32,
    },
  ];

export function resourceFactFieldDefinitions(
  customFields: readonly ResourceIndexCustomFieldDefinition[],
): readonly ResourceFactFieldDefinition[] {
  return [...BUILTIN_RESOURCE_FACT_FIELD_DEFINITIONS, ...customFields];
}

type ResourceItemStageStatusTone =
  | "normal"
  | "complete"
  | "muted"
  | "pending"
  | "stale"
  | "danger";

type ResourceItemStageStatus = Readonly<{
  label: string;
  tone: ResourceItemStageStatusTone;
}>;
type ResourceIndexClassificationValueView =
  ResourceIndexFactSnapshot["classifications"][number]["generated"];

export type ResourceReviewDraftItem = Readonly<{
  unitId?: string;
  entryId: string;
  itemId: string | null;
  fieldDrafts: Readonly<Record<string, ResourceReviewFieldDraft>>;
  classificationTouched: boolean;
  classificationId: string | null;
  indexingNoteTouched?: boolean;
  indexingNote?: string;
}>;

export type ResourceReviewDraft = ReadonlyMap<string, ResourceReviewDraftItem>;

export type ResourceReviewFieldDraft = Readonly<{
  status: "known" | "not_available";
  value: string;
}>;

type Stage1ReviewDraftRecovery = Readonly<{
  schema_version: 1;
  queue_fence: string;
  direct_queue_fence?: string;
  fact_direct_dirty?: boolean;
  saved_at_unix_ms: number;
  review_draft: ReadonlyArray<readonly [string, ResourceReviewDraftItem]>;
  // Legacy keys stay decodable so v1 local payloads can be migrated, but their
  // values are never restored into the active review state.
  structure_actions: readonly unknown[];
  denied_unit_ids: readonly unknown[];
  direct_draft: ReadonlyArray<readonly [string, ResourceStage1DirectUnitDraft]>;
  direct_structure_draft: ReadonlyArray<
    readonly [string, ResourceStage1StructureReviewDraftItem]
  >;
}>;

const STAGE1_REVIEW_RECOVERY_PREFIX = "yichen.stage1-review-draft.v1";
const STAGE1_REVIEW_AUTOSAVE_MS = 1_200;

function stage1ReviewRecoveryKey(
  ownerId: string | null | undefined,
  workspaceId: string | null | undefined,
): string {
  return `${STAGE1_REVIEW_RECOVERY_PREFIX}:${encodeURIComponent(ownerId ?? "local")}:${encodeURIComponent(workspaceId ?? "default")}`;
}

function stage1ReviewQueueFence(
  review: ResourceIndexReviewLoadResultView,
): string {
  const identities = [
    ...review.units.map((unit) => [
      "legacy",
      unit.entry_id,
      unit.unit_id,
      unit.payload_sha256,
    ]),
    ...(review.stage1_direct_reviews ?? []).flatMap((projection) =>
      projection.units.map((unit) => [
        "direct",
        unit.review_binding?.entry_id ?? projection.session_id,
        unit.review_binding?.unit_id ?? unit.fact.target.target_id,
        unit.review_binding?.payload_sha256 ?? "unbound",
      ]),
    ),
    ...(review.stage1_direct_structure_reviews ?? []).map((projection) => [
      "structure",
      projection.review_binding.entry_id,
      projection.review_binding.unit_id,
      projection.review_binding.payload_sha256,
    ]),
  ];
  identities.sort((left, right) =>
    JSON.stringify(left).localeCompare(JSON.stringify(right)),
  );
  return JSON.stringify(identities);
}

function stage1DirectReviewQueueFence(
  review: ResourceIndexReviewLoadResultView,
): string {
  const identities = (review.stage1_direct_reviews ?? []).flatMap(
    (projection) =>
      projection.units.map((unit) => [
        "direct",
        unit.review_binding?.entry_id ?? projection.session_id,
        unit.review_binding?.unit_id ?? unit.fact.target.target_id,
        unit.review_binding?.payload_sha256 ?? "unbound",
      ]),
  );
  identities.sort((left, right) =>
    JSON.stringify(left).localeCompare(JSON.stringify(right)),
  );
  return JSON.stringify(identities);
}

function stage1RecoveryDirectQueueFence(
  recovery: Stage1ReviewDraftRecovery,
): string | null {
  if (typeof recovery.direct_queue_fence === "string") {
    return recovery.direct_queue_fence;
  }
  try {
    const identities = JSON.parse(recovery.queue_fence);
    if (!Array.isArray(identities)) return null;
    const directIdentities = identities.filter(
      (identity): identity is unknown[] =>
        Array.isArray(identity) && identity[0] === "direct",
    );
    directIdentities.sort((left, right) =>
      JSON.stringify(left).localeCompare(JSON.stringify(right)),
    );
    return JSON.stringify(directIdentities);
  } catch {
    return null;
  }
}

function readStage1ReviewRecovery(
  ownerId: string | null | undefined,
  workspaceId: string | null | undefined,
): Stage1ReviewDraftRecovery | null {
  if (typeof window === "undefined") return null;
  try {
    const raw = window.localStorage.getItem(
      stage1ReviewRecoveryKey(ownerId, workspaceId),
    );
    if (raw === null) return null;
    const parsed = JSON.parse(raw) as Partial<Stage1ReviewDraftRecovery>;
    return parsed.schema_version === 1 &&
      typeof parsed.queue_fence === "string" &&
      Array.isArray(parsed.review_draft) &&
      Array.isArray(parsed.structure_actions) &&
      Array.isArray(parsed.denied_unit_ids) &&
      Array.isArray(parsed.direct_draft) &&
      Array.isArray(parsed.direct_structure_draft)
      ? (parsed as Stage1ReviewDraftRecovery)
      : null;
  } catch {
    return null;
  }
}

function writeStage1ReviewRecovery(
  ownerId: string | null | undefined,
  workspaceId: string | null | undefined,
  recovery: Stage1ReviewDraftRecovery,
): boolean {
  if (typeof window === "undefined") return false;
  try {
    window.localStorage.setItem(
      stage1ReviewRecoveryKey(ownerId, workspaceId),
      JSON.stringify(recovery),
    );
    return true;
  } catch {
    return false;
  }
}

function clearStage1ReviewRecovery(
  ownerId: string | null | undefined,
  workspaceId: string | null | undefined,
): void {
  if (typeof window === "undefined") return;
  try {
    window.localStorage.removeItem(
      stage1ReviewRecoveryKey(ownerId, workspaceId),
    );
  } catch {
    // Cleanup failure must not change review publication state.
  }
}

type ResourceStage1DirectPromptTemplateView =
  Readonly<ResourceStage1DirectPromptTemplate>;
type ResourceStage1DirectPromptCatalogView =
  Readonly<ResourceStage1DirectPromptCatalog>;
type ResourceStage1DirectPromptTemplateEditView =
  Readonly<ResourceStage1DirectPromptTemplateEdit>;
type Stage1WorkflowPresentationView = Readonly<Stage1WorkflowPresentation>;

const STAGE1_WORKFLOW_NODE_WIDTH = 142;
const STAGE1_WORKFLOW_NODE_HEIGHT = 72;

export type ResourceItemIndexingNoteUpdateRequest = Readonly<{
  entry_id: string;
  item_id: string;
  expected_document_revision: number | null;
  indexing_note: string;
}>;

type ResourceIndexItemInstructionPatchView = Readonly<{
  item_id: string;
  indexing_note: string;
}>;

export const RESOURCE_MANAGER_REFRESH_INTERVALS = [
  { seconds: 30, label: "30 秒" },
  { seconds: 60, label: "1 分钟" },
  { seconds: 300, label: "5 分钟" },
  { seconds: 900, label: "15 分钟" },
  { seconds: 1_800, label: "30 分钟" },
  { seconds: 3_600, label: "1 小时" },
] as const;

const DEFAULT_REFRESH_INTERVAL_SECONDS = 300;
const RESOURCE_MANAGER_OBSOLETE_CLEANUP_BATCH_SIZE = 512;
const TERMINAL_CATALOG_SYNC_RETRY_DELAYS_MS = [1_000, 2_000, 4_000] as const;
export const RESOURCE_MANAGER_TERMINAL_CATALOG_SYNC_MAX_ATTEMPTS =
  TERMINAL_CATALOG_SYNC_RETRY_DELAYS_MS.length + 1;
export const INDEX_CONFIRMATION_WARNING =
  "如对某个资源项有特殊要求，请先在该资源项的查看页填写。";

export type ResourceManagerTerminalCatalogSyncScheduler = {
  setTimeout(callback: () => void, delayMs: number): unknown;
  clearTimeout(timerId: unknown): void;
};

type ResourceManagerTerminalCatalogSyncRetry = {
  start(options: {
    load: () => Promise<unknown>;
    onFailure: (error: unknown, attempt: number, maxAttempts: number) => void;
    onSuccess: () => void;
    onExhausted: () => void;
  }): void;
  cancel(): void;
  isActive(): boolean;
};

export function createResourceManagerTerminalCatalogSyncRetry(
  scheduler: ResourceManagerTerminalCatalogSyncScheduler = {
    setTimeout: (callback, delayMs) => globalThis.setTimeout(callback, delayMs),
    clearTimeout: (timerId) =>
      globalThis.clearTimeout(
        timerId as ReturnType<typeof globalThis.setTimeout>,
      ),
  },
): ResourceManagerTerminalCatalogSyncRetry {
  let generation = 0;
  let active = false;
  let timerId: unknown = null;

  const clearTimer = () => {
    if (timerId === null) return;
    scheduler.clearTimeout(timerId);
    timerId = null;
  };
  const cancel = () => {
    generation += 1;
    active = false;
    clearTimer();
  };

  return {
    start(options) {
      cancel();
      active = true;
      const currentGeneration = generation;
      let attempt = 0;
      const run = () => {
        if (!active || currentGeneration !== generation) return;
        attempt += 1;
        void Promise.resolve()
          .then(options.load)
          .then(() => {
            if (!active || currentGeneration !== generation) return;
            active = false;
            options.onSuccess();
          })
          .catch((error: unknown) => {
            if (!active || currentGeneration !== generation) return;
            options.onFailure(
              error,
              attempt,
              RESOURCE_MANAGER_TERMINAL_CATALOG_SYNC_MAX_ATTEMPTS,
            );
            if (
              attempt >= RESOURCE_MANAGER_TERMINAL_CATALOG_SYNC_MAX_ATTEMPTS
            ) {
              active = false;
              options.onExhausted();
              return;
            }
            const delayMs =
              TERMINAL_CATALOG_SYNC_RETRY_DELAYS_MS[attempt - 1] ??
              TERMINAL_CATALOG_SYNC_RETRY_DELAYS_MS[2];
            timerId = scheduler.setTimeout(() => {
              timerId = null;
              run();
            }, delayMs);
          });
      };
      run();
    },
    cancel,
    isActive: () => active,
  };
}

export function resourceManagerTerminalSyncFailureLabel(
  loadError: unknown,
  reviewLoadError: unknown,
  attempt: number,
  maxAttempts: number,
): string {
  const code =
    loadError instanceof DesktopRuntimeError
      ? loadError.code
      : "resource.manager_catalog_sync_failed";
  const target = reviewLoadError === loadError ? "资源审查队列" : "资源列表";
  return attempt < maxAttempts
    ? `索引任务已结束，但${target}同步失败；正在自动重试 ${attempt}/${maxAttempts}（${code}）`
    : `索引任务已结束，但${target}同步失败；已停止自动重试，请点击刷新（${code}）`;
}

const dateTimeFormatter = new Intl.DateTimeFormat("zh-CN", {
  year: "numeric",
  month: "2-digit",
  day: "2-digit",
  hour: "2-digit",
  minute: "2-digit",
  second: "2-digit",
  hour12: false,
});

export function resourceManagerDirectoryPickerRequest(
  _action: ResourceManagerPickerAction,
  requestId: string,
): SystemFilePickerRequest {
  return {
    request_id: requestId,
    mode: "directories",
    multiple: false,
    recursive: true,
    title: "选择资源范围",
    filters: [],
    purpose: "resource.manager_scan",
  };
}

export function resourceManagerCredentialAcquireRequest(): ResourceManagerCredentialAcquireRequest {
  return {};
}

export function resourceManagerAutomaticIndexRequest(
  scope: ResourceManagerScanScope,
  prompt: string,
  schemeRevision: number,
  bindingRevision: number,
  executionMode: ResourceIndexStageExecutionMode = "automatic",
  selections: readonly ResourceManagerStage1PackageSelection[] = [],
  structureOnly = false,
  force = false,
): ResourceManagerStage1IndexRequest {
  return {
    scan_scope_id: scope.scan_scope_id,
    expected_generation: scope.generation,
    prompt,
    execution_mode: executionMode,
    stage1_structure_only: structureOnly,
    force,
    expected_scheme_revision: schemeRevision,
    expected_binding_revision: bindingRevision,
    selections: selections.map((selection) => ({
      ...selection,
      target_item_ids: [...selection.target_item_ids],
    })),
  };
}

const EMPTY_STAGE1_STRUCTURE_PROPOSAL_PATHS: readonly string[] = [];

export function resourceManagerStage1StructureProposalPaths(
  reviews: readonly ResourceStage1StructureReviewProjectionView[],
  entryId: string | null,
): readonly string[] {
  if (entryId === null) return EMPTY_STAGE1_STRUCTURE_PROPOSAL_PATHS;
  return (
    reviews.find((projection) => projection.review_binding.entry_id === entryId)
      ?.proposed_boundary_paths ?? EMPTY_STAGE1_STRUCTURE_PROPOSAL_PATHS
  );
}

function executionRouteKey(
  route: Pick<LlmToolboxRouteCatalogEntry, "channel_id" | "model_id">,
): string {
  return JSON.stringify([route.channel_id, route.model_id]);
}

function bindingIntentEquals(
  left: ResourceIndexModelBindingIntent,
  right: ResourceIndexModelBindingIntent,
): boolean {
  return (
    left.kind === right.kind &&
    (left.kind === "use_default" ||
      (right.kind === "explicit" &&
        left.channel_id === right.channel_id &&
        left.model_id === right.model_id))
  );
}

export function resourceIndexExecutionRoutes(
  state: ResourceIndexExecutionBindingLoadResult,
): LlmToolboxRouteCatalogEntry[] {
  return (state.route_catalog?.routes ?? []).filter(
    (route) =>
      route.operation === state.target.operation &&
      state.target.required_capabilities.every((capability) =>
        route.capabilities.includes(capability),
      ),
  );
}

function executionRouteLabel(
  route: Pick<LlmToolboxRouteCatalogEntry, "channel_id" | "model_id">,
): string {
  return `${route.channel_id} / ${route.model_id}`;
}

function executionRouteAvailabilityLabel(
  route: LlmToolboxRouteCatalogEntry,
): string {
  if (route.invocable) return "当前可调用";
  switch (route.unavailable_reason) {
    case "llm.workbench.channel_disabled":
      return "渠道当前已停用";
    case "llm.workbench.channel_credential_missing":
      return "渠道凭证尚未配置";
    case "llm.local.model_missing":
    case "llm.local.model_unknown":
      return "本地模型文件缺失";
    case "llm.local.runtime_missing":
      return "本地模型运行环境缺失";
    case "llm.local.manifest_invalid":
    case "llm.local.model_integrity_failed":
    case "llm.local.runtime_integrity_failed":
      return "本地模型文件校验失败";
    default:
      return "当前不可调用";
  }
}

function explicitIntentForSelection(
  route: Pick<LlmToolboxRouteCatalogEntry, "channel_id" | "model_id">,
): ResourceIndexModelBindingIntent {
  return {
    kind: "explicit",
    channel_id: route.channel_id,
    model_id: route.model_id,
  };
}

export function ResourceExecutionBindingPanel({
  state,
  draft,
  busy,
  onDraftChange,
  onSave,
}: Readonly<{
  state: ResourceIndexExecutionBindingLoadResult;
  draft: ResourceIndexModelBindingIntent;
  busy: boolean;
  onDraftChange: (intent: ResourceIndexModelBindingIntent) => void;
  onSave: () => void;
}>) {
  const routes = resourceIndexExecutionRoutes(state);
  const defaultRoute = state.route_catalog?.default_chat_route ?? null;
  const defaultEntry =
    defaultRoute === null
      ? undefined
      : routes.find(
          (route) =>
            route.channel_id === defaultRoute.channel_id &&
            route.model_id === defaultRoute.model_id &&
            route.definition_fingerprint ===
              defaultRoute.definition_fingerprint,
        );
  const currentExplicitRoute =
    draft.kind === "explicit"
      ? routes.find(
          (route) =>
            route.channel_id === draft.channel_id &&
            route.model_id === draft.model_id,
        )
      : undefined;
  const persistedExplicit =
    state.binding.intent.kind === "explicit" ? state.binding.intent : undefined;
  const explicitDraftAvailable =
    routes.length > 0 || persistedExplicit !== undefined;
  const dirty = !bindingIntentEquals(state.binding.intent, draft);
  const explicitRouteMissing =
    draft.kind === "explicit" && currentExplicitRoute === undefined;

  let defaultStatus =
    state.route_catalog === null
      ? "LLM 工作台目录暂不可用，仍可保存默认模型模式"
      : "LLM 工作台尚未设置默认对话模型";
  if (defaultRoute !== null) {
    defaultStatus = `当前默认：${executionRouteLabel(defaultRoute)}`;
    if (defaultEntry === undefined) {
      defaultStatus += "（当前目录中不存在）";
    } else if (!defaultEntry.invocable) {
      defaultStatus += `（${executionRouteAvailabilityLabel(defaultEntry)}）`;
    }
  }

  let explicitStatus = "请选择一个工作台模型";
  if (draft.kind === "explicit") {
    if (currentExplicitRoute === undefined) {
      explicitStatus = "已绑定模型不在当前工作台目录中";
    } else {
      explicitStatus = `所选模型${executionRouteAvailabilityLabel(currentExplicitRoute)}`;
    }
  }

  function selectExplicitMode() {
    if (draft.kind === "explicit") return;
    if (persistedExplicit !== undefined) {
      onDraftChange(persistedExplicit);
      return;
    }
    const route = routes.find((candidate) => candidate.invocable) ?? routes[0];
    if (route !== undefined) onDraftChange(explicitIntentForSelection(route));
  }

  return (
    <section
      className="resource-manager__execution-binding"
      aria-labelledby="resource-manager-execution-binding-title"
    >
      <div className="resource-manager__execution-binding-heading">
        <strong id="resource-manager-execution-binding-title">
          索引执行模型
        </strong>
        <span>资源语义索引 · 配置版本 {state.binding.revision}</span>
      </div>
      <fieldset className="resource-manager__execution-binding-modes">
        <legend>索引执行模型来源</legend>
        <button
          type="button"
          aria-pressed={draft.kind === "use_default"}
          disabled={busy}
          onClick={() => onDraftChange({ kind: "use_default" })}
          {...effectAttributes("press_feedback")}
        >
          使用工作台默认
        </button>
        <button
          type="button"
          aria-pressed={draft.kind === "explicit"}
          disabled={busy || !explicitDraftAvailable}
          onClick={selectExplicitMode}
          {...effectAttributes("press_feedback")}
        >
          指定模型
        </button>
      </fieldset>
      <div className="resource-manager__execution-binding-route">
        {draft.kind === "explicit" ? (
          <select
            aria-label="指定索引执行模型"
            value={executionRouteKey(draft)}
            disabled={busy}
            onChange={(event) => {
              const route = routes.find(
                (candidate) =>
                  executionRouteKey(candidate) === event.currentTarget.value,
              );
              if (route !== undefined) {
                onDraftChange(explicitIntentForSelection(route));
              }
            }}
          >
            {currentExplicitRoute === undefined ? (
              <option value={executionRouteKey(draft)}>
                {executionRouteLabel(draft)}（当前目录中不存在）
              </option>
            ) : null}
            {routes.map((route) => (
              <option
                key={executionRouteKey(route)}
                value={executionRouteKey(route)}
              >
                {executionRouteLabel(route)}
                {route.invocable ? "" : "（当前不可用）"}
              </option>
            ))}
          </select>
        ) : (
          <span className="resource-manager__execution-binding-default">
            {defaultStatus}
          </span>
        )}
        <span
          className="resource-manager__execution-binding-status"
          aria-live="polite"
        >
          {draft.kind === "explicit"
            ? explicitStatus
            : "创建索引批次时读取工作台默认模型"}
        </span>
      </div>
      <button
        type="button"
        className="resource-manager__execution-binding-save"
        disabled={busy || !dirty || explicitRouteMissing}
        onClick={onSave}
        {...effectAttributes("press_feedback")}
      >
        {busy ? (
          <LoaderCircle
            className="resource-manager__spinner"
            size={15}
            aria-hidden="true"
          />
        ) : (
          <Save size={15} aria-hidden="true" />
        )}
        保存模型选择
      </button>
    </section>
  );
}

export function createResourceIndexCustomField(
  fields: readonly ResourceIndexCustomFieldDefinition[],
): ResourceIndexCustomFieldDefinition {
  const usedIds = new Set(fields.map((field) => field.field_id));
  let sequence = 1;
  while (usedIds.has(`custom_field_${sequence}`)) sequence += 1;
  return {
    field_id: `custom_field_${sequence}`,
    display_name: `自定义字段 ${sequence}`,
    explanation: "说明这个字段描述的资源信息及其适用边界。",
    instructions: "填写与资源直接相关的内容。",
    format: "paragraph",
    min_values: 1,
    max_values: 1,
    options: [],
  };
}

export function applyResourceIndexCustomFieldFormat(
  field: ResourceIndexCustomFieldDefinition,
  format: ResourceIndexCustomFieldFormat,
): ResourceIndexCustomFieldDefinition {
  return {
    ...field,
    format,
    min_values: 1,
    max_values: format === "term_list" ? 5 : format === "multi_choice" ? 2 : 1,
    options:
      format === "single_choice" || format === "multi_choice"
        ? ["选项一", "选项二"]
        : [],
  };
}

function invalidVisibleText(value: string, maxBytes: number): boolean {
  return (
    value.trim() === "" ||
    new TextEncoder().encode(value).byteLength > maxBytes ||
    value.includes("\0")
  );
}

export function validateResourceIndexCustomFields(
  fields: readonly ResourceIndexCustomFieldDefinition[],
  systemFieldIds: readonly string[] = [],
): string[] {
  const errors: string[] = [];
  const seenIds = new Set<string>();
  const reservedIds = new Set(systemFieldIds);

  if (fields.length > 32) {
    errors.push("自定义字段不能超过 32 个。");
  }

  fields.forEach((field, index) => {
    const label = field.display_name.trim() || `第 ${index + 1} 个字段`;
    if (
      field.field_id === "" ||
      field.field_id.length > 128 ||
      !/^[\x21-\x7e]+$/u.test(field.field_id)
    ) {
      errors.push(`${label}：字段 ID 必须是无空格的 ASCII 文本。`);
    } else if (reservedIds.has(field.field_id)) {
      errors.push(`${label}：字段 ID 不能与系统字段重复。`);
    } else if (seenIds.has(field.field_id)) {
      errors.push(`${label}：字段 ID 与另一个自定义字段重复。`);
    }
    seenIds.add(field.field_id);

    if (invalidVisibleText(field.display_name, 128)) {
      errors.push(`${label}：显示名称不能为空且不能超过 128 字节。`);
    }
    if (invalidVisibleText(field.explanation ?? "", 2_048)) {
      errors.push(`${label}：字段解释不能为空且不能超过 2048 字节。`);
    }
    if (invalidVisibleText(field.instructions, 2_048)) {
      errors.push(`${label}：填写要求不能为空且不能超过 2048 字节。`);
    }

    const boundsAreValid =
      Number.isInteger(field.min_values) &&
      Number.isInteger(field.max_values) &&
      field.min_values >= 1 &&
      field.max_values >= field.min_values &&
      field.max_values <= 64;
    if (!boundsAreValid) {
      errors.push(`${label}：数量必须在 1 到 64 之间，且最少不能大于最多。`);
    }

    const scalarFormat =
      field.format === "paragraph" ||
      field.format === "single_term" ||
      field.format === "single_choice";
    if (
      boundsAreValid &&
      scalarFormat &&
      (field.min_values !== 1 || field.max_values !== 1)
    ) {
      errors.push(`${label}：当前格式只能填写 1 个值。`);
    }

    const choiceFormat =
      field.format === "single_choice" || field.format === "multi_choice";
    if (choiceFormat) {
      const optionSet = new Set<string>();
      if (field.options.length === 0 || field.options.length > 64) {
        errors.push(`${label}：固定选项必须包含 1 到 64 项。`);
      }
      for (const option of field.options) {
        if (invalidVisibleText(option, 128)) {
          errors.push(`${label}：固定选项不能为空且不能超过 128 字节。`);
          break;
        }
        if (optionSet.has(option)) {
          errors.push(`${label}：固定选项不能重复。`);
          break;
        }
        optionSet.add(option);
      }
      if (
        boundsAreValid &&
        field.format === "multi_choice" &&
        field.max_values > field.options.length
      ) {
        errors.push(`${label}：最多数量不能超过固定选项数量。`);
      }
    } else if (field.options.length > 0) {
      errors.push(`${label}：自由填写格式不能包含固定选项。`);
    }
  });

  return errors;
}

export function formatResourceCustomFieldValue(value: unknown): string {
  if (typeof value === "string") return value;
  if (typeof value === "boolean") return value ? "是" : "否";
  if (typeof value === "number" && Number.isFinite(value)) return String(value);
  if (value === null) return "空";
  if (Array.isArray(value)) {
    if (
      value.every(
        (item) =>
          typeof item === "string" ||
          typeof item === "boolean" ||
          (typeof item === "number" && Number.isFinite(item)) ||
          item === null,
      )
    ) {
      return value.map(formatResourceCustomFieldValue).join("、");
    }
  }
  return "无法显示（格式不受支持）";
}

export function resourceManagerIndexStatusLabel(status: number): string {
  switch (status) {
    case 0:
      return "未索引";
    case 1:
      return "索引中";
    case 2:
      return "已索引";
    case 3:
      return "待更新";
    case 4:
      return "更新中";
    case 5:
      return "失败";
    case 6:
      return "不可用";
    case 7:
      return "等待索引执行器";
    default:
      return "未知";
  }
}

export function resourceManagerSourceStatusLabel(
  resource: Pick<ResourceManagerResourceInfo, "status" | "source_issue"> & {
    index_execution?: {
      last_feedback_code: string | null;
    };
  },
): string {
  switch (resource.source_issue) {
    case "credential_missing":
    case "container_missing":
      return "文件缺失";
    case "credential_invalid":
      return "凭证损坏";
    case "credential_empty":
      return "凭证为空";
    case "credential_not_recognized":
      return "不是有效凭证";
    case "credential_archive_too_large":
      return "凭证文件过大";
    case "credential_archive_invalid":
      return "凭证归档损坏";
    case "credential_checksum_mismatch":
      return "凭证校验失败";
    case "credential_content_invalid":
      return "凭证内容无效";
    case "credential_version_unsupported":
      return "凭证版本较新";
    case "source_unreadable":
      return "无法读取";
    default:
      if (
        resource.index_execution?.last_feedback_code ===
        "resource.index_document_invalid"
      ) {
        return "索引内容损坏";
      }
      if (
        resource.status === 2 &&
        resource.index_execution?.last_feedback_code ===
          "resource.index_completed_with_gaps"
      ) {
        return "已索引（信息待补全）";
      }
      return resourceManagerIndexStatusLabel(resource.status);
  }
}

export function resourceManagerCanRemoveMissing(
  resource: Pick<ResourceManagerResourceInfo, "source_issue">,
): boolean {
  return (
    resource.source_issue === "credential_missing" ||
    resource.source_issue === "container_missing"
  );
}

function resourceManagerCanDeleteInvalidCredential(
  resource: ResourceManagerResourceInfo,
): boolean {
  return (
    (resource.source_issue !== null &&
      resource.source_issue !== "credential_missing" &&
      resource.source_issue !== "container_missing") ||
    resource.index_execution.last_feedback_code ===
      "resource.index_document_invalid"
  );
}

function resourceManagerCanReplaceInvalidCredential(
  resource: ResourceManagerResourceInfo,
): boolean {
  return (
    resourceManagerCanDeleteInvalidCredential(resource) &&
    resource.source_issue !== "credential_version_unsupported"
  );
}

export function resourceManagerRemoveMissingRequest(
  scope: ResourceManagerScanScope,
  resources: readonly Pick<
    ResourceManagerResourceInfo,
    "entry_id" | "record_revision" | "source_issue"
  >[],
  selectedEntryIds: ReadonlySet<string>,
): ResourceManagerRemoveMissingRequest {
  return {
    scan_scope_id: scope.scan_scope_id,
    expected_generation: scope.generation,
    selections: resources
      .filter(
        (resource) =>
          selectedEntryIds.has(resource.entry_id) &&
          resourceManagerCanRemoveMissing(resource),
      )
      .map((resource) => ({
        entry_id: resource.entry_id,
        expected_revision: resource.record_revision,
      })),
  };
}

export function resourceManagerRefreshSelections(
  resources: readonly Pick<
    ResourceManagerResourceInfo,
    "entry_id" | "record_revision"
  >[],
  selectedEntryIds: ReadonlySet<string>,
): ResourceManagerForceUpdateSelection[] {
  if (selectedEntryIds.size === 0) return [];
  return resources
    .filter((resource) => selectedEntryIds.has(resource.entry_id))
    .map((resource) => ({
      entry_id: resource.entry_id,
      expected_revision: resource.record_revision,
    }))
    .sort((left, right) => left.entry_id.localeCompare(right.entry_id));
}

export function resourceManagerObsoleteFieldCleanupSelections(
  resources: readonly Pick<
    ResourceManagerResourceInfo,
    "entry_id" | "record_revision" | "credential_revision" | "items"
  >[],
  selectedEntryIds: ReadonlySet<string>,
  selectedItemKeys: ReadonlySet<string>,
  wholePackageEntryIds: ReadonlySet<string>,
): ResourceManagerObsoleteFieldCleanupSelection[] {
  const global = selectedEntryIds.size === 0;
  return resources
    .filter((resource) => global || selectedEntryIds.has(resource.entry_id))
    .map((resource) => {
      const itemIds =
        global || wholePackageEntryIds.has(resource.entry_id)
          ? null
          : resource.items
              .filter((item) =>
                selectedItemKeys.has(
                  resourceItemSelectionKey(resource.entry_id, item.item_id),
                ),
              )
              .map((item) => item.item_id)
              .sort();
      return {
        entry_id: resource.entry_id,
        expected_record_revision: resource.record_revision,
        expected_credential_revision: resource.credential_revision,
        item_ids: itemIds,
      };
    })
    .filter(
      (selection) =>
        selection.item_ids === null || selection.item_ids.length > 0,
    )
    .sort((left, right) => left.entry_id.localeCompare(right.entry_id));
}

export function resourceManagerObsoleteFieldCleanupBatches(
  selections: readonly ResourceManagerObsoleteFieldCleanupSelection[],
): ResourceManagerObsoleteFieldCleanupSelection[][] {
  const batches: ResourceManagerObsoleteFieldCleanupSelection[][] = [];
  for (
    let offset = 0;
    offset < selections.length;
    offset += RESOURCE_MANAGER_OBSOLETE_CLEANUP_BATCH_SIZE
  ) {
    batches.push(
      selections.slice(
        offset,
        offset + RESOURCE_MANAGER_OBSOLETE_CLEANUP_BATCH_SIZE,
      ),
    );
  }
  return batches;
}

export function resourceManagerCommandFailureLabel(
  error: unknown,
  action: "load" | "scan",
): string {
  const fallback = action === "load" ? "资源目录加载失败" : "资源引入失败";
  if (!(error instanceof DesktopRuntimeError)) return fallback;
  const labels: Readonly<Record<string, string>> = {
    "resource.manager_directory_reference_rejected":
      "所选目录授权已失效，请重新选择",
    "resource.manager_root_unavailable": "所选资源目录不可访问",
    "resource.manager_credential_exists": "资源包内已存在同名凭证",
    "resource.manager_credential_write_failed":
      "资源凭证认领失败，请检查目录写入权限",
    "resource.manager_catalog_stale": "资源目录已变化，请刷新后重试",
    "resource.manager_review_pending":
      "上一轮事实索引尚未完成资源审查，请先完成并保存资源审查表",
    "resource.manager_storage_unavailable": "资源目录存储暂不可用",
    "resource.manager_storage_integrity_failed": "资源目录兼容校验失败",
  };
  const causeCode =
    typeof error.safeParams?.cause_code === "string" &&
    error.safeParams.cause_code.trim() !== ""
      ? error.safeParams.cause_code
      : null;
  const diagnostic = [
    error.code,
    causeCode === null ? null : `原因：${causeCode}`,
    error.traceId.trim().length > 0 ? `追踪 ${error.traceId}` : null,
  ]
    .filter((part): part is string => part !== null)
    .join("；");
  return `${labels[error.code] ?? fallback}（${diagnostic}）`;
}

export function resourceIndexCommandFailureLabel(
  error: unknown,
  action: "index" | "force_update" | "fact_rerun",
): string {
  const fallback =
    action === "index"
      ? "资源索引请求建立失败"
      : action === "fact_rerun"
        ? "资源包限定范围重索引任务建立失败"
        : "指定索引更新失败";
  if (!(error instanceof DesktopRuntimeError)) return fallback;
  const labels: Readonly<Record<string, string>> = {
    "resource.manager_catalog_stale": "资源目录已变化，请刷新后重试",
    "resource.manager_execution_binding_stale":
      "索引模型配置已变化，请重新载入后重试",
    "resource.manager_index_already_pending":
      "所选资源已有索引任务，请在任务区查看或取消原任务",
    "resource.manager_review_pending":
      "上一轮事实索引尚未完成资源审查，请先完成并保存资源审查表",
    "resource.manager_storage_unavailable": "索引存储暂不可用",
    "resource.manager_storage_conflict": "索引任务保存冲突，请刷新后重试",
    "resource.manager_mixed_automatic_stages":
      "所选资源处于不同索引阶段，请分开选择后重试",
    "resource.index_pipeline_registry_unavailable": "分类管道目录暂不可用",
    "resource.index_pipeline_registry_invalid": "分类管道配置未通过校验",
    "resource.index_fact_rerun_index_active":
      "该资源已有索引任务，请在任务区查看或取消原任务",
    "resource.index_fact_rerun_snapshot_unavailable":
      "当前资源没有可供替换的事实索引快照",
    "resource.index_fact_rerun_precondition_changed":
      "资源项或事实索引已经变化，请刷新后重试",
    "resource.stage1.structure_not_configured":
      "所选资源包尚未完成结构判断，请先执行结构判断并确认正式资源项已保存",
    "resource.index_fact_patch_contract_invalid":
      "填写内容不符合当前字段或分类定义；旧字段可保留或撤销，但不能写入新的无效值",
  };
  return `${labels[error.code] ?? fallback}（${error.code}）`;
}

export function resourceManagerAutomaticIndexCandidateCount(
  resources: readonly (Pick<
    ResourceManagerResourceInfo,
    "status" | "is_latest"
  > &
    Partial<Pick<ResourceManagerResourceInfo, "index_stage">>)[],
  executionMode: ResourceIndexStageExecutionMode = "automatic",
  runnableClassificationIds?: ReadonlySet<string>,
): number {
  return resources.filter((resource) => {
    if (executionMode === "classification_pipeline") {
      return (
        ![1, 4, 6, 7].includes(resource.status) &&
        resourceManagerCanEnterClassificationStage(
          resource,
          runnableClassificationIds,
        ) &&
        !resource.index_stage?.receipts.classifications.some(
          (receipt) => receipt.status === "completed",
        )
      );
    }
    return (
      resource.status === 0 ||
      resource.status === 3 ||
      resource.status === 5 ||
      (resource.status === 2 && resource.is_latest === false)
    );
  }).length;
}

export function resourceManagerStructureActionUnavailableReason(options: {
  busy: boolean;
  catalogLoaded: boolean;
  credentialReadPending: boolean;
  indexSchemeLoaded: boolean;
}): string | null {
  if (options.busy) return "资源管理器正在处理其他操作";
  if (!options.catalogLoaded) return "资源目录尚未加载完成";
  if (options.credentialReadPending) {
    return "正在读取资源凭证，完整目录就绪后才能执行结构判断";
  }
  if (!options.indexSchemeLoaded) return "索引方案尚未加载完成";
  return null;
}

function resourceStructureWorkbenchFeedback(code: string): string | null {
  switch (code) {
    case "llm.workbench.chat_unconfigured":
      return "对话工作台尚未配置默认主模型";
    case "llm.workbench.operation_forbidden":
      return "对话工作台拒绝了结构判断操作";
    case "resource.structure.agent_name_pool_exhausted":
      return "工作台任务名额已满，未接纳本次请求，请稍后重试";
    case "llm.workbench.request_invalid":
    case "resource.structure.task_protocol_invalid":
    case "resource.structure.task_unconfirmed":
      return "无法确认工作台处理结果，请先核对任务状态";
    case "resource.structure.task_transport_unavailable":
      return "无法与对话工作台通信";
    default:
      return null;
  }
}

export function resourceManagerStructureRegistrationNotice(
  result: ResourceManagerIndexResult,
): string {
  const skipped = [
    result.skipped_current_count > 0
      ? `${result.skipped_current_count} 包已有正式资源项`
      : null,
    result.skipped_active_count > 0
      ? `${result.skipped_active_count} 包已有活动任务`
      : null,
    result.skipped_unavailable_count > 0
      ? `${result.skipped_unavailable_count} 包不可用`
      : null,
  ].filter((reason) => reason !== null);
  const summary =
    result.batches.length === 0
      ? "没有登记新的结构判断任务"
      : `资源侧已登记结构判断：${result.runs.length} 个资源包，共 ${result.batches.length} 个批次；登记不代表工作台已接纳`;
  return skipped.length === 0
    ? summary
    : `${summary}。跳过：${skipped.join("、")}`;
}

function resourceManagerStructureSubmissionFailureLabel(error: unknown): string {
  if (error instanceof DesktopRuntimeError) {
    const feedback = resourceStructureWorkbenchFeedback(error.code);
    if (feedback !== null) return `${feedback}（${error.code}）`;
    if (error.code === "resource.manager_missing_selection_changed") {
      return `部分所选资源包不可用，请刷新后重试（${error.code}）`;
    }
  }
  return resourceIndexCommandFailureLabel(error, "index");
}

export function resourceManagerStructureTaskStatus(
  activity: ResourceManagerIndexBatchActivity,
): string {
  const terminal = resourceIndexActivityTerminalStatus(activity);
  if (terminal === "cancelled") return "结构判断任务已取消";

  const failedRun = activity.run_progress.find(
    (run) => run.status === "failed" && run.last_feedback_code !== null,
  );
  const code =
    failedRun?.last_feedback_code ??
    resourceIndexActivityNotice(activity)?.feedbackCode ?? null;
  const feedback = code === null ? null : resourceStructureWorkbenchFeedback(code);
  const failedCount = activity.progress.failed_count;
  const detail = code === null ? "" : `（${code}）`;

  if (terminal === "failed" || failedCount > 0) {
    const status = failedCount > 0
      ? `${failedCount} 个资源包的结构判断任务失败`
      : "结构判断任务失败";
    return `${status}${feedback === null ? "" : `：${feedback}`}${detail}`;
  }
  if (terminal === "completed") return "结构判断任务已结束";
  if (feedback !== null) return `${feedback}${detail}`;
  switch (activity.progress.control.state) {
    case "paused":
      return "结构判断任务已暂停";
    case "pause_requested":
      return "结构判断任务正在暂停";
    case "cancel_requested":
      return "结构判断任务正在取消";
    case "committing":
      return "正在保存正式资源项";
    default:
      break;
  }
  if (activity.progress.status === "running") return "结构判断正在执行";
  if (activity.progress.status === "waiting_for_channel") {
    return `结构判断正在等待工作台处理${detail}`;
  }
  return `结构判断正在排队${detail}`;
}

function factKey(itemId: string | null, fieldId: string): string {
  return JSON.stringify([itemId, fieldId]);
}

export function resourceReviewDraftKey(
  entryId: string,
  itemId: string | null,
  unitId = entryId,
): string {
  return JSON.stringify([entryId, unitId, itemId]);
}

function resourceStage1DirectDraftKey(
  projection: Pick<
    ResourceStage1ReviewProjectionView,
    "session_id" | "generation"
  >,
  unit: ResourceStage1ReviewUnitWithBinding,
): string {
  return JSON.stringify([
    projection.session_id,
    projection.generation,
    unit.fact.target.target_id,
  ]);
}

function resourceStage1DirectReplacementText(value: unknown): string {
  if (typeof value === "string") return value;
  if (value === null || value === undefined) return "";
  try {
    return JSON.stringify(value, null, 2);
  } catch {
    return "";
  }
}

function parseResourceStage1DirectReplacement(
  value: string,
  requireObject = false,
): Readonly<{ ok: boolean; value: unknown }> {
  const normalized = value.trim();
  if (normalized === "") return { ok: false, value: null };
  let parsed: unknown;
  try {
    parsed = JSON.parse(normalized) as unknown;
  } catch {
    parsed = normalized;
  }
  return {
    ok:
      !requireObject ||
      (typeof parsed === "object" && parsed !== null && !Array.isArray(parsed)),
    value: parsed,
  };
}

function resourceStage1DirectIdentityMode(
  unit: ResourceStage1ReviewUnitWithBinding,
): ResourceStage1DirectIdentityMode {
  const target = unit.fact.target;
  if (target.identity_candidate === null) return "unresolved";
  return target.identity_state === "confirmed" ? "use_research" : "uncertain";
}

function resourceStage1DirectClassificationMode(
  unit: ResourceStage1ReviewUnitWithBinding,
): ResourceStage1DirectClassificationMode {
  const target = unit.fact.target;
  if (target.classification_id === null) return "unresolved";
  return target.classification_state === "known" ? "use_research" : "uncertain";
}

function resourceStage1DirectFieldMode(
  field: ResourceStage1ReviewUnitWithBinding["fact"]["fields"][number],
  minimumValues = 0,
): ResourceStage1DirectFieldMode {
  if (field.research_state === "known" && field.candidate_value !== null) {
    return "use_research";
  }
  if (field.candidate_value !== null || field.research_state === "conflict") {
    return "uncertain";
  }
  return minimumValues > 0 ? "unresolved" : "not_available";
}

function resourceStage1ValuesEqual(left: unknown, right: unknown): boolean {
  try {
    return JSON.stringify(left) === JSON.stringify(right);
  } catch {
    return false;
  }
}

function resourceStage1DirectIdentityResearchAvailable(
  unit: ResourceStage1ReviewUnitWithBinding,
): boolean {
  const candidate = unit.fact.target.identity_candidate;
  return (
    unit.fact.target.identity_state === "confirmed" &&
    typeof candidate === "object" &&
    candidate !== null &&
    !Array.isArray(candidate)
  );
}

function resourceStage1DirectClassificationResearchAvailable(
  unit: ResourceStage1ReviewUnitWithBinding,
): boolean {
  return (
    unit.fact.target.classification_state === "known" &&
    unit.fact.target.classification_id?.trim() !== ""
  );
}

function resourceStage1DirectFieldResearchAvailable(
  field: ResourceStage1ReviewUnitWithBinding["fact"]["fields"][number],
): boolean {
  return field.research_state === "known" && field.candidate_value !== null;
}

function resourceStage1DirectRestoreMode(
  mode: ResourceStage1DirectFieldMode,
  fallback: ResourceStage1DirectFieldMode,
  researchAvailable: boolean,
  verificationAvailable: boolean,
): ResourceStage1DirectFieldMode {
  if (mode === "use_research" && !researchAvailable) return fallback;
  if (mode === "use_verification" && !verificationAvailable) return fallback;
  return mode;
}

function resourceStage1DirectDraftFromSavedDecision(
  unit: ResourceStage1ReviewUnitWithBinding,
  fallback: ResourceStage1DirectUnitDraft,
): ResourceStage1DirectUnitDraft {
  const saved = unit.saved_decision;
  if (saved === null || saved === undefined || saved.kind !== "fact") {
    return fallback;
  }
  const identity: ResourceStage1DirectValueDraft =
    saved.identity_decision.kind === "replace"
      ? {
          mode: resourceStage1ValuesEqual(
            saved.identity_decision.value,
            unit.fact.target.identity_verification_candidate,
          )
            ? "use_verification"
            : "replace",
          replacement: resourceStage1DirectReplacementText(
            saved.identity_decision.value,
          ),
        }
      : {
          mode: resourceStage1DirectRestoreMode(
            saved.identity_decision.kind,
            fallback.identity.mode,
            resourceStage1DirectIdentityResearchAvailable(unit),
            unit.fact.target.identity_verification_candidate !== null,
          ),
          replacement: fallback.identity.replacement,
        };
  const classification: ResourceStage1DirectValueDraft =
    saved.classification_decision.kind === "replace"
      ? {
          mode:
            saved.classification_decision.classification_id ===
            unit.fact.target.classification_verification_id
              ? "use_verification"
              : "replace",
          replacement: saved.classification_decision.classification_id,
        }
      : {
          mode: resourceStage1DirectRestoreMode(
            saved.classification_decision.kind,
            fallback.classification.mode,
            resourceStage1DirectClassificationResearchAvailable(unit),
            unit.fact.target.classification_verification_id !== null,
          ),
          replacement: fallback.classification.replacement,
        };
  const savedFields = new Map(
    saved.field_decisions.map((field) => [field.field_id, field.decision]),
  );
  const fields = Object.fromEntries(
    unit.fact.fields.map((field) => {
      const savedField = savedFields.get(field.field_id);
      const fallbackField = fallback.fields[field.field_id] ?? {
        mode: "unresolved" as const,
        replacement: "",
      };
      if (savedField === undefined) return [field.field_id, fallbackField];
      return [
        field.field_id,
        savedField.kind === "replace"
          ? {
              mode: "replace" as const,
              replacement: resourceStage1DirectReplacementText(
                savedField.value,
              ),
            }
          : {
              mode: resourceStage1DirectRestoreMode(
                savedField.kind,
                fallbackField.mode,
                resourceStage1DirectFieldResearchAvailable(field),
                field.verified_value !== null,
              ),
              replacement: fallbackField.replacement,
            },
      ];
    }),
  );
  return {
    rejected:
      saved.identity_decision.kind === "reject" ||
      saved.classification_decision.kind === "reject" ||
      saved.field_decisions.some((field) => field.decision.kind === "reject"),
    identity,
    classification,
    fields,
  };
}

function resourceStage1DirectSanitizeDraft(
  unit: ResourceStage1ReviewUnitWithBinding,
  draft: ResourceStage1DirectUnitDraft,
): ResourceStage1DirectUnitDraft {
  const target = unit.fact.target;
  return {
    ...draft,
    identity: {
      ...draft.identity,
      mode: resourceStage1DirectRestoreMode(
        draft.identity.mode,
        "unresolved",
        resourceStage1DirectIdentityResearchAvailable(unit),
        target.identity_verification_candidate !== null,
      ),
    },
    classification: {
      ...draft.classification,
      mode: resourceStage1DirectRestoreMode(
        draft.classification.mode,
        "unresolved",
        resourceStage1DirectClassificationResearchAvailable(unit),
        target.classification_verification_id !== null,
      ),
    },
    fields: Object.fromEntries(
      unit.fact.fields.map((field) => {
        const fieldDraft = draft.fields[field.field_id] ?? {
          mode: "unresolved" as const,
          replacement: "",
        };
        return [
          field.field_id,
          {
            ...fieldDraft,
            mode: resourceStage1DirectRestoreMode(
              fieldDraft.mode,
              "unresolved",
              resourceStage1DirectFieldResearchAvailable(field),
              field.verified_value !== null,
            ),
          },
        ];
      }),
    ),
  };
}

export function resourceStage1DirectDraftRejectsUnit(
  draft: ResourceStage1DirectUnitDraft,
): boolean {
  return (
    draft.rejected ||
    draft.identity.mode === "reject" ||
    draft.classification.mode === "reject" ||
    Object.values(draft.fields).some((field) => field.mode === "reject")
  );
}

function resourceStage1DirectClearValueRejection(
  draft: ResourceStage1DirectValueDraft,
): ResourceStage1DirectValueDraft {
  return draft.mode === "reject" ? { ...draft, mode: "unresolved" } : draft;
}

export function resourceStage1DirectDraftWithUnitRejection(
  draft: ResourceStage1DirectUnitDraft,
  rejected: boolean,
): ResourceStage1DirectUnitDraft {
  if (rejected) return { ...draft, rejected: true };
  return {
    ...draft,
    rejected: false,
    identity: resourceStage1DirectClearValueRejection(draft.identity),
    classification: resourceStage1DirectClearValueRejection(
      draft.classification,
    ),
    fields: Object.fromEntries(
      Object.entries(draft.fields).map(([fieldId, field]) => [
        fieldId,
        resourceStage1DirectClearValueRejection(field),
      ]),
    ),
  };
}

export function resourceStage1DirectRejectUnitLabel(
  targetKind: ResourceStage1PendingResource["target_kind"],
): string {
  return targetKind === "package" ? "排除整个资源包" : "排除整个资源项";
}

function resourceStage1DirectValueHasIssue(
  draft: ResourceStage1DirectValueDraft,
  researchAvailable: boolean,
  verificationAvailable: boolean,
  replacementRequiresObject = false,
): boolean {
  if (draft.mode === "use_research") return !researchAvailable;
  if (draft.mode === "use_verification") return !verificationAvailable;
  if (draft.mode === "replace") {
    return !parseResourceStage1DirectReplacement(
      draft.replacement,
      replacementRequiresObject,
    ).ok;
  }
  if (
    draft.mode === "uncertain" ||
    draft.mode === "exception" ||
    draft.mode === "not_available"
  ) {
    return false;
  }
  return draft.mode === "unresolved";
}

export function resourceStage1DirectUnitIssueCount(
  unit: ResourceStage1ReviewUnitWithBinding,
  draft: ResourceStage1DirectUnitDraft,
): number {
  if (resourceStage1DirectDraftRejectsUnit(draft)) return 0;
  const target = unit.fact.target;
  return (
    Number(
      resourceStage1DirectValueHasIssue(
        draft.identity,
        resourceStage1DirectIdentityResearchAvailable(unit),
        target.identity_verification_candidate !== null,
        true,
      ),
    ) +
    Number(
      resourceStage1DirectValueHasIssue(
        draft.classification,
        resourceStage1DirectClassificationResearchAvailable(unit),
        target.classification_verification_id !== null,
      ),
    ) +
    unit.fact.fields.reduce((count, field) => {
      const fieldDraft = draft.fields[field.field_id] ?? {
        mode: "unresolved" as const,
        replacement: "",
      };
      return (
        count +
        Number(
          resourceStage1DirectValueHasIssue(
            fieldDraft,
            resourceStage1DirectFieldResearchAvailable(field),
            field.verified_value !== null,
          ),
        )
      );
    }, 0)
  );
}

export function resourceStage1DirectDraftFromReviews(
  reviews: readonly ResourceStage1ReviewProjectionView[],
): Map<string, ResourceStage1DirectUnitDraft> {
  const next = new Map<string, ResourceStage1DirectUnitDraft>();
  for (const projection of reviews) {
    for (const unit of projection.units) {
      const contracts = new Map(
        projection.frozen_schema.field_contracts.map((contract) => [
          contract.field_id,
          contract,
        ]),
      );
      const fallback: ResourceStage1DirectUnitDraft = {
        rejected: false,
        identity: {
          mode: resourceStage1DirectIdentityMode(unit),
          replacement: resourceStage1DirectReplacementText(
            unit.fact.target.identity_candidate,
          ),
        },
        classification: {
          mode: resourceStage1DirectClassificationMode(unit),
          replacement: unit.fact.target.classification_id ?? "",
        },
        fields: Object.fromEntries(
          unit.fact.fields.map((field) => [
            field.field_id,
            {
              mode: resourceStage1DirectFieldMode(
                field,
                contracts.get(field.field_id)?.minimum_values ?? 0,
              ),
              replacement: resourceStage1DirectReplacementText(
                field.candidate_value,
              ),
            },
          ]),
        ),
      };
      const restored = resourceStage1DirectDraftFromSavedDecision(
        unit,
        fallback,
      );
      next.set(
        resourceStage1DirectDraftKey(projection, unit),
        unit.fact.target.target_kind === "package" &&
          resourceStage1DirectDraftRejectsUnit(restored)
          ? resourceStage1DirectDraftWithUnitRejection(restored, false)
          : restored,
      );
    }
  }
  return next;
}

export function resourceStage1DirectDraftFromRecovery(
  reviews: readonly ResourceStage1ReviewProjectionView[],
  recoveredEntries: ReadonlyArray<
    readonly [string, ResourceStage1DirectUnitDraft]
  >,
): Map<string, ResourceStage1DirectUnitDraft> {
  const recovered = new Map(recoveredEntries);
  const next = resourceStage1DirectDraftFromReviews(reviews);
  for (const projection of reviews) {
    for (const unit of projection.units) {
      const key = resourceStage1DirectDraftKey(projection, unit);
      const candidate = recovered.get(key);
      if (candidate === undefined) continue;
      const restored = resourceStage1DirectSanitizeDraft(unit, candidate);
      next.set(
        key,
        unit.fact.target.target_kind === "package" &&
          resourceStage1DirectDraftRejectsUnit(restored)
          ? resourceStage1DirectDraftWithUnitRejection(restored, false)
          : restored,
      );
    }
  }
  return next;
}

function resourceStage1DirectIdentityDecision(
  unit: ResourceStage1ReviewUnitWithBinding,
  draft: ResourceStage1DirectValueDraft,
): ResourceStage1IdentityDecision | null {
  if (draft.mode === "use_research") {
    return resourceStage1DirectIdentityResearchAvailable(unit)
      ? { kind: "use_research" }
      : null;
  }
  if (draft.mode === "reject") return { kind: "reject" };
  if (draft.mode === "uncertain") {
    return unit.fact.target.identity_candidate === null
      ? { kind: "unresolved" }
      : { kind: "replace", value: unit.fact.target.identity_candidate };
  }
  if (draft.mode === "exception") return { kind: "exception" };
  if (draft.mode === "unresolved" || draft.mode === "not_available") {
    return { kind: "unresolved" };
  }
  if (draft.mode === "use_verification") {
    const value = unit.fact.target.identity_verification_candidate;
    return value === null ? null : { kind: "replace", value };
  }
  const replacement = parseResourceStage1DirectReplacement(
    draft.replacement,
    true,
  );
  return replacement.ok ? { kind: "replace", value: replacement.value } : null;
}

function resourceStage1DirectClassificationDecision(
  unit: ResourceStage1ReviewUnitWithBinding,
  draft: ResourceStage1DirectValueDraft,
): ResourceStage1ClassificationDecision | null {
  if (draft.mode === "use_research") {
    return resourceStage1DirectClassificationResearchAvailable(unit)
      ? { kind: "use_research" }
      : null;
  }
  if (draft.mode === "reject") return { kind: "reject" };
  if (draft.mode === "uncertain") {
    const classificationId = unit.fact.target.classification_id;
    return classificationId === null || classificationId.trim() === ""
      ? null
      : { kind: "replace", classification_id: classificationId };
  }
  if (
    draft.mode === "unresolved" ||
    draft.mode === "exception" ||
    draft.mode === "not_available"
  ) {
    return { kind: "unresolved" };
  }
  const classificationId =
    draft.mode === "use_verification"
      ? unit.fact.target.classification_verification_id
      : draft.replacement.trim();
  return classificationId === null || classificationId === ""
    ? null
    : { kind: "replace", classification_id: classificationId };
}

function resourceStage1DirectFieldDecision(
  field: ResourceStage1ReviewUnitWithBinding["fact"]["fields"][number],
  draft: ResourceStage1DirectValueDraft,
): ResourceStage1FieldDecisionKind | null {
  if (draft.mode === "use_research") {
    return resourceStage1DirectFieldResearchAvailable(field)
      ? { kind: "use_research" }
      : null;
  }
  if (draft.mode === "use_verification") {
    return field.verified_value === null ? null : { kind: "use_verification" };
  }
  if (draft.mode === "uncertain") {
    return field.candidate_value === null
      ? { kind: "unresolved" }
      : { kind: "use_research" };
  }
  if (draft.mode === "exception") return { kind: "exception" };
  if (draft.mode === "not_available") return { kind: "not_available" };
  if (draft.mode === "unresolved") return { kind: "unresolved" };
  if (draft.mode === "reject") return { kind: "reject" };
  const replacement = parseResourceStage1DirectReplacement(draft.replacement);
  return replacement.ok ? { kind: "replace", value: replacement.value } : null;
}

function resourceStage1DirectUnitHasBlockedCell(
  projection: ResourceStage1ReviewProjectionView,
  unit: ResourceStage1ReviewUnitWithBinding,
  draft: ResourceStage1DirectUnitDraft,
): boolean {
  const classificationOptions =
    projection.frozen_schema.classification_definitions.map((definition) => ({
      value: definition.classification_id,
      label: definition.display_name,
    }));
  if (
    resourceStage1ReviewCellTone({
      kind: "classification",
      fieldId: "classification",
      required: true,
      value: unit.fact.target.classification_id,
      draft: draft.classification,
      options: classificationOptions,
    }) === "blocked"
  ) {
    return true;
  }
  const contracts = new Map(
    projection.frozen_schema.field_contracts.map((contract) => [
      contract.field_id,
      contract,
    ]),
  );
  const hasOriginalTitleField = unit.fact.fields.some(
    (field) =>
      field.field_id === "identity.original_title" ||
      field.field_id === "fact.official_original_names",
  );
  if (
    !hasOriginalTitleField &&
    resourceStage1ReviewCellTone({
      kind: "identity",
      fieldId: "identity",
      required: true,
      value: unit.fact.target.identity_candidate,
      draft: draft.identity,
    }) === "blocked"
  ) {
    return true;
  }
  return unit.fact.fields.some((field) => {
    const contract = contracts.get(field.field_id);
    return (
      resourceStage1ReviewCellTone({
        kind: "field",
        fieldId: field.field_id,
        required: (contract?.minimum_values ?? 0) > 0,
        value: field.candidate_value,
        draft: draft.fields[field.field_id] ?? {
          mode:
            (contract?.minimum_values ?? 0) > 0
              ? "unresolved"
              : "not_available",
          replacement: "",
        },
      }) === "blocked"
    );
  });
}

function resourceStage1DirectSaveDecision(
  projection: ResourceStage1ReviewProjectionView,
  unit: ResourceStage1ReviewUnitWithBinding,
  draft: ResourceStage1DirectUnitDraft | undefined,
): ResourceStage1ReviewUnitSaveDecisionView | null {
  const binding = unit.review_binding;
  if (binding === null || binding === undefined || draft === undefined)
    return null;
  const rejectsUnit = resourceStage1DirectDraftRejectsUnit(draft);
  if (unit.fact.target.target_kind === "package" && rejectsUnit) return null;
  if (
    !rejectsUnit &&
    resourceStage1DirectUnitHasBlockedCell(projection, unit, draft)
  ) {
    return null;
  }
  const identityDecision = rejectsUnit
    ? ({ kind: "reject" } as const)
    : resourceStage1DirectIdentityDecision(unit, draft.identity);
  const classificationDecision = rejectsUnit
    ? ({ kind: "reject" } as const)
    : resourceStage1DirectClassificationDecision(unit, draft.classification);
  if (identityDecision === null || classificationDecision === null) return null;
  const fieldDecisions = unit.fact.fields.map((field) => {
    const decision = rejectsUnit
      ? ({ kind: "reject" } as const)
      : resourceStage1DirectFieldDecision(
          field,
          draft.fields[field.field_id] ?? {
            mode: "unresolved",
            replacement: "",
          },
        );
    return decision === null ? null : { field_id: field.field_id, decision };
  });
  if (fieldDecisions.some((decision) => decision === null)) return null;
  return {
    entry_id: binding.entry_id,
    unit_id: binding.unit_id,
    payload_sha256: binding.payload_sha256,
    session_id: projection.session_id,
    generation: projection.generation,
    target_id: unit.fact.target.target_id,
    decision: {
      kind: "fact",
      confirmed_draft_revision: unit.fact.target.source_draft_revision,
      identity_decision: identityDecision,
      classification_decision: classificationDecision,
      field_decisions: fieldDecisions.filter(
        (decision): decision is NonNullable<typeof decision> =>
          decision !== null,
      ),
      operator_revision: binding.operator_revision,
      reviewed_record_sha256: null,
    },
  };
}

export function resourceStage1DirectSaveDecisions(
  reviews: readonly ResourceStage1ReviewProjectionView[],
  draft: ResourceStage1DirectReviewDraft,
): ResourceStage1ReviewUnitSaveDecisionView[] {
  return reviews
    .flatMap((projection) =>
      projection.units.flatMap((unit) => {
        const decision = resourceStage1DirectSaveDecision(
          projection,
          unit,
          draft.get(resourceStage1DirectDraftKey(projection, unit)),
        );
        return decision === null ? [] : [decision];
      }),
    )
    .sort((left, right) =>
      left.entry_id === right.entry_id
        ? left.unit_id.localeCompare(right.unit_id)
        : left.entry_id.localeCompare(right.entry_id),
    );
}

export function resourceStage1DirectDecisionIsApprovalReady(
  decision: ResourceStage1ReviewUnitSaveDecisionView,
): boolean {
  if (decision.decision.kind !== "fact") return false;
  return (
    decision.decision.identity_decision.kind !== "reject" &&
    decision.decision.classification_decision.kind !== "reject" &&
    decision.decision.field_decisions.every(
      (field) => field.decision.kind !== "reject",
    )
  );
}

export function resourceStage1DirectDecisionIsComplete(
  decision: ResourceStage1ReviewUnitSaveDecisionView,
): boolean {
  if (decision.decision.kind !== "fact") return false;
  return (
    decision.decision.identity_decision.kind !== "reject" &&
    decision.decision.classification_decision.kind !== "reject" &&
    decision.decision.field_decisions.every(
      (field) => field.decision.kind !== "reject",
    )
  );
}

function resourceStage1StructureDraftKey(
  projection: ResourceStage1StructureReviewProjectionView,
): string {
  return JSON.stringify([
    projection.session_id,
    projection.generation,
    projection.source_draft_revision,
  ]);
}

function resourceStage1CandidateValue(
  candidate: ResourceStage1PendingResource,
): ResourceStage1CandidateValue {
  return {
    target_kind: candidate.target_kind,
    parent_candidate_ref: candidate.parent_candidate_id,
    mechanical_label: candidate.mechanical_label,
    relation: candidate.relation,
    containing_group: candidate.containing_group,
    source_node_refs: [...candidate.source_node_refs],
    component_refs: [...candidate.component_refs],
    attachment_refs: [...candidate.attachment_refs],
    excluded_refs: [...candidate.excluded_refs],
    snapshot_selectors: [...candidate.snapshot_selectors],
    boundary_state: candidate.boundary_state ?? "ready",
    boundary_note: candidate.boundary_note,
  };
}

export function resourceStage1StructureDraftFromReviews(
  reviews: readonly ResourceStage1StructureReviewProjectionView[],
): Map<string, ResourceStage1StructureReviewDraftItem> {
  return new Map(
    reviews.map((projection) => {
      const saved =
        projection.saved_decision?.kind === "structure"
          ? projection.saved_decision
          : null;
      const savedByCandidate = new Map(
        saved?.structure_decisions.flatMap((decision) =>
          decision.action === "add"
            ? []
            : [[decision.candidate_id, decision] as const],
        ) ?? [],
      );
      return [
        resourceStage1StructureDraftKey(projection),
        {
          candidates: Object.fromEntries(
            projection.candidates.map((candidate) => {
              const savedCandidate = savedByCandidate.get(
                candidate.candidate_id,
              );
              return [
                candidate.candidate_id,
                {
                  mode: savedCandidate?.action ?? ("undecided" as const),
                  replacement: JSON.stringify(
                    savedCandidate?.action === "replace"
                      ? savedCandidate.candidate_value
                      : resourceStage1CandidateValue(candidate),
                    null,
                    2,
                  ),
                },
              ];
            }),
          ),
          additions:
            saved?.structure_decisions.flatMap((decision) =>
              decision.action === "add"
                ? [
                    {
                      decisionLocalKey: decision.decision_local_key,
                      value: JSON.stringify(decision.candidate_value, null, 2),
                    },
                  ]
                : [],
            ) ?? [],
        },
      ];
    }),
  );
}

const RESOURCE_STAGE1_MAX_REFERENCE_ITEMS = 64;

function resourceStage1IdentifierIsValid(value: unknown): value is string {
  return (
    typeof value === "string" &&
    value.length > 0 &&
    value.length <= 128 &&
    /^[\x21-\x7e]+$/u.test(value)
  );
}

function resourceStage1TextIsValid(
  value: unknown,
  maximumCharacters: number,
): value is string {
  return (
    typeof value === "string" &&
    value.trim() !== "" &&
    !value.includes("\0") &&
    [...value].length <= maximumCharacters
  );
}

function resourceStage1OptionalTextIsValid(
  value: unknown,
  maximumCharacters: number,
): value is string | null | undefined {
  return (
    value === null ||
    value === undefined ||
    resourceStage1TextIsValid(value, maximumCharacters)
  );
}

function resourceStage1ReferenceListIsValid(
  value: unknown,
  required: boolean,
): value is string[] {
  if (
    !Array.isArray(value) ||
    (required && value.length === 0) ||
    value.length > RESOURCE_STAGE1_MAX_REFERENCE_ITEMS
  ) {
    return false;
  }
  const seen = new Set<string>();
  for (const reference of value) {
    if (!resourceStage1TextIsValid(reference, 1_024) || seen.has(reference)) {
      return false;
    }
    seen.add(reference);
  }
  return true;
}

function resourceStage1SnapshotSelectorsAreValid(
  value: unknown,
): value is ResourceStage1CandidateValue["snapshot_selectors"] {
  if (
    !Array.isArray(value) ||
    value.length > RESOURCE_STAGE1_MAX_REFERENCE_ITEMS
  ) {
    return false;
  }
  const seen = new Set<string>();
  for (const selector of value) {
    if (
      selector === null ||
      typeof selector !== "object" ||
      Array.isArray(selector)
    ) {
      return false;
    }
    const record = selector as Readonly<Record<string, unknown>>;
    if (
      !resourceStage1IdentifierIsValid(record.snapshot_id) ||
      !resourceStage1IdentifierIsValid(record.group_id) ||
      typeof record.member_set_sha256 !== "string" ||
      !/^[0-9a-f]{64}$/u.test(record.member_set_sha256) ||
      typeof record.count !== "number" ||
      !Number.isSafeInteger(record.count) ||
      record.count <= 0
    ) {
      return false;
    }
    const key = `${record.snapshot_id}\0${record.group_id}`;
    if (seen.has(key)) return false;
    seen.add(key);
  }
  return true;
}

function parseResourceStage1CandidateValue(
  value: string,
): ResourceStage1CandidateValue | null {
  let parsed: unknown;
  try {
    parsed = JSON.parse(value) as unknown;
  } catch {
    return null;
  }
  if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) {
    return null;
  }
  const record = parsed as Readonly<Record<string, unknown>>;
  const targetKind = record.target_kind;
  const parentCandidateRef = record.parent_candidate_ref ?? null;
  const relation = record.relation;
  const containingGroup = record.containing_group ?? null;
  const sourceNodeRefs = record.source_node_refs;
  const componentRefs = record.component_refs;
  const attachmentRefs = record.attachment_refs;
  const excludedRefs = record.excluded_refs;
  const snapshotSelectors = record.snapshot_selectors;
  const boundaryState = record.boundary_state ?? "ready";
  const boundaryNote = record.boundary_note ?? null;
  if (
    (targetKind !== "package" && targetKind !== "item") ||
    (relation !== "standalone" &&
      relation !== "primary" &&
      relation !== "attachment") ||
    (boundaryState !== "ready" && boundaryState !== "needs_review") ||
    (parentCandidateRef !== null &&
      !resourceStage1IdentifierIsValid(parentCandidateRef)) ||
    !resourceStage1TextIsValid(record.mechanical_label, 1_024) ||
    !resourceStage1OptionalTextIsValid(containingGroup, 128) ||
    !resourceStage1ReferenceListIsValid(sourceNodeRefs, true) ||
    !resourceStage1ReferenceListIsValid(componentRefs, false) ||
    !resourceStage1ReferenceListIsValid(attachmentRefs, false) ||
    !resourceStage1ReferenceListIsValid(excludedRefs, false) ||
    !resourceStage1SnapshotSelectorsAreValid(snapshotSelectors) ||
    !resourceStage1OptionalTextIsValid(boundaryNote, 16_384) ||
    (boundaryState === "needs_review" && boundaryNote === null) ||
    (targetKind === "package" && parentCandidateRef !== null) ||
    (relation === "attachment" && parentCandidateRef === null)
  ) {
    return null;
  }
  const structuralRefs = [...componentRefs, ...attachmentRefs, ...excludedRefs];
  if (new Set(structuralRefs).size !== structuralRefs.length) return null;
  return {
    target_kind: targetKind,
    parent_candidate_ref: parentCandidateRef,
    mechanical_label: record.mechanical_label,
    relation,
    containing_group: containingGroup,
    source_node_refs: [...sourceNodeRefs],
    component_refs: [...componentRefs],
    attachment_refs: [...attachmentRefs],
    excluded_refs: [...excludedRefs],
    snapshot_selectors: snapshotSelectors.map((selector) => ({ ...selector })),
    boundary_state: boundaryState,
    boundary_note: boundaryNote,
  };
}

export function resourceStage1NextAdditionKey(
  additions: readonly Readonly<{ decisionLocalKey: string }>[],
): string {
  const used = new Set(additions.map((addition) => addition.decisionLocalKey));
  let nextNumber = additions.reduce((maximum, addition) => {
    const match = /^manual-add-(\d+)$/u.exec(addition.decisionLocalKey);
    if (match === null) return maximum;
    const value = Number(match[1]);
    return Number.isSafeInteger(value) ? Math.max(maximum, value) : maximum;
  }, 0);
  let candidate: string;
  do {
    nextNumber += 1;
    candidate = `manual-add-${nextNumber}`;
  } while (used.has(candidate));
  return candidate;
}

function resourceStage1StructureDecisionSetIsValid(
  projection: ResourceStage1StructureReviewProjectionView,
  decisions: readonly ResourceStage1StructureDecision[],
): boolean {
  if (decisions.length === 0 || decisions.length > 64) return false;
  const sourceById = new Map(
    projection.candidates.map((candidate) => [
      candidate.candidate_id,
      candidate,
    ]),
  );
  const additionKeys = new Set<string>();
  for (const decision of decisions) {
    if (decision.action !== "add") continue;
    if (
      !resourceStage1IdentifierIsValid(decision.decision_local_key) ||
      additionKeys.has(decision.decision_local_key)
    ) {
      return false;
    }
    additionKeys.add(decision.decision_local_key);
  }
  const resolveReference = (reference: string | null) =>
    reference === null
      ? null
      : additionKeys.has(reference)
        ? `addition:${reference}`
        : `candidate:${reference}`;
  const candidates = decisions.flatMap((decision) => {
    if (decision.action === "exclude") return [];
    if (decision.action === "add") {
      return [
        {
          reference: `addition:${decision.decision_local_key}`,
          value: decision.candidate_value,
        },
      ];
    }
    const source = sourceById.get(decision.candidate_id);
    if (source === undefined) return [];
    return [
      {
        reference: `candidate:${decision.candidate_id}`,
        value:
          decision.action === "replace"
            ? decision.candidate_value
            : resourceStage1CandidateValue(source),
      },
    ];
  });
  const packages = candidates.filter(
    (candidate) => candidate.value.target_kind === "package",
  );
  if (packages.length !== 1) return false;
  const packageReference = packages[0]?.reference;
  return candidates.every(
    (candidate) =>
      candidate.value.boundary_state === "ready" &&
      (candidate.value.target_kind === "package"
        ? candidate.value.parent_candidate_ref === null
        : resolveReference(candidate.value.parent_candidate_ref) ===
          packageReference),
  );
}

function resourceStage1StructureDraftSaveDecision(
  projection: ResourceStage1StructureReviewProjectionView,
  draft: ResourceStage1StructureReviewDraftItem | undefined,
): ResourceStage1ReviewUnitSaveDecisionView | null {
  if (draft === undefined) return null;
  const structureDecisions: ResourceStage1StructureDecision[] = [];
  for (const candidate of projection.candidates) {
    const candidateDraft = draft.candidates[candidate.candidate_id];
    if (candidateDraft === undefined || candidateDraft.mode === "undecided") {
      continue;
    }
    if (candidateDraft.mode === "keep" || candidateDraft.mode === "exclude") {
      structureDecisions.push({
        action: candidateDraft.mode,
        candidate_id: candidate.candidate_id,
      });
      continue;
    }
    const candidateValue = parseResourceStage1CandidateValue(
      candidateDraft.replacement,
    );
    if (candidateValue === null) return null;
    structureDecisions.push({
      action: "replace",
      candidate_id: candidate.candidate_id,
      candidate_value: candidateValue,
    });
  }
  const additionKeys = new Set<string>();
  for (const addition of draft.additions) {
    const decisionLocalKey = addition.decisionLocalKey.trim();
    const candidateValue = parseResourceStage1CandidateValue(addition.value);
    if (
      !resourceStage1IdentifierIsValid(decisionLocalKey) ||
      additionKeys.has(decisionLocalKey) ||
      candidateValue === null
    ) {
      return null;
    }
    additionKeys.add(decisionLocalKey);
    structureDecisions.push({
      action: "add",
      decision_local_key: decisionLocalKey,
      candidate_value: candidateValue,
    });
  }
  if (structureDecisions.length === 0 || structureDecisions.length > 64) {
    return null;
  }
  return {
    entry_id: projection.review_binding.entry_id,
    unit_id: projection.review_binding.unit_id,
    payload_sha256: projection.review_binding.payload_sha256,
    session_id: projection.session_id,
    generation: projection.generation,
    target_id: "package-root",
    decision: {
      kind: "structure",
      source_draft_revision: projection.source_draft_revision,
      structure_decisions: structureDecisions,
      operator_revision: projection.review_binding.operator_revision,
    },
  };
}

export function resourceStage1StructureDraftSaveDecisions(
  reviews: readonly ResourceStage1StructureReviewProjectionView[],
  draft: ResourceStage1StructureReviewDraft,
): ResourceStage1ReviewUnitSaveDecisionView[] {
  return reviews
    .flatMap((projection) => {
      const decision = resourceStage1StructureDraftSaveDecision(
        projection,
        draft.get(resourceStage1StructureDraftKey(projection)),
      );
      return decision === null ? [] : [decision];
    })
    .sort((left, right) =>
      left.entry_id === right.entry_id
        ? left.unit_id.localeCompare(right.unit_id)
        : left.entry_id.localeCompare(right.entry_id),
    );
}

function resourceStage1StructureSaveDecision(
  projection: ResourceStage1StructureReviewProjectionView,
  draft: ResourceStage1StructureReviewDraftItem | undefined,
): ResourceStage1ReviewUnitSaveDecisionView | null {
  if (draft === undefined) return null;
  const candidateDecisions = projection.candidates.map((candidate) => {
    const candidateDraft = draft.candidates[candidate.candidate_id];
    if (candidateDraft === undefined) return null;
    if (candidateDraft.mode === "undecided") return null;
    if (candidateDraft.mode === "keep") {
      return {
        action: "keep",
        candidate_id: candidate.candidate_id,
      } satisfies ResourceStage1StructureDecision;
    }
    if (candidateDraft.mode === "exclude") {
      return {
        action: "exclude",
        candidate_id: candidate.candidate_id,
      } satisfies ResourceStage1StructureDecision;
    }
    const candidateValue = parseResourceStage1CandidateValue(
      candidateDraft.replacement,
    );
    return candidateValue === null
      ? null
      : ({
          action: "replace",
          candidate_id: candidate.candidate_id,
          candidate_value: candidateValue,
        } satisfies ResourceStage1StructureDecision);
  });
  if (candidateDecisions.some((decision) => decision === null)) return null;
  const additions = draft.additions.map((addition) => {
    const candidateValue = parseResourceStage1CandidateValue(addition.value);
    return candidateValue === null || addition.decisionLocalKey.trim() === ""
      ? null
      : ({
          action: "add",
          decision_local_key: addition.decisionLocalKey.trim(),
          candidate_value: candidateValue,
        } satisfies ResourceStage1StructureDecision);
  });
  if (additions.some((decision) => decision === null)) return null;
  const structureDecisions = [...candidateDecisions, ...additions].filter(
    (decision): decision is ResourceStage1StructureDecision =>
      decision !== null,
  );
  if (
    !resourceStage1StructureDecisionSetIsValid(projection, structureDecisions)
  ) {
    return null;
  }
  return {
    entry_id: projection.review_binding.entry_id,
    unit_id: projection.review_binding.unit_id,
    payload_sha256: projection.review_binding.payload_sha256,
    session_id: projection.session_id,
    generation: projection.generation,
    target_id: "package-root",
    decision: {
      kind: "structure",
      source_draft_revision: projection.source_draft_revision,
      structure_decisions: structureDecisions,
      operator_revision: projection.review_binding.operator_revision,
    },
  };
}

export function resourceStage1StructureSaveDecisions(
  reviews: readonly ResourceStage1StructureReviewProjectionView[],
  draft: ResourceStage1StructureReviewDraft,
): ResourceStage1ReviewUnitSaveDecisionView[] {
  return reviews
    .flatMap((projection) => {
      const decision = resourceStage1StructureSaveDecision(
        projection,
        draft.get(resourceStage1StructureDraftKey(projection)),
      );
      return decision === null ? [] : [decision];
    })
    .sort((left, right) =>
      left.entry_id === right.entry_id
        ? left.unit_id.localeCompare(right.unit_id)
        : left.entry_id.localeCompare(right.entry_id),
    );
}

function resourceFactFieldAllowsNotAvailable(fieldId: string): boolean {
  return !["fact.official_original_names", "fact.resource_type"].includes(
    fieldId,
  );
}

function reviewFieldContractAllowsNotAvailable(
  contract: ResourceIndexReviewFactFieldContractView,
): boolean {
  const explicit = (contract as unknown as Readonly<Record<string, unknown>>)
    .not_available_allowed;
  return typeof explicit === "boolean"
    ? explicit
    : resourceFactFieldAllowsNotAvailable(contract.field_id);
}

function reviewFieldDraftIsComplete(
  draft: ResourceReviewFieldDraft | undefined,
  notAvailableAllowed = true,
): boolean {
  return (
    (draft?.status === "not_available" && notAvailableAllowed) ||
    (draft?.status === "known" && draft.value.trim() !== "")
  );
}

function fieldStatusIsTerminal(status: string): boolean {
  return status === "known" || status === "not_available";
}

function factStatusPassesReview(status: string, fieldId?: string): boolean {
  return (
    status === "known" ||
    (status === "not_available" &&
      (fieldId === undefined || resourceFactFieldAllowsNotAvailable(fieldId)))
  );
}

export function resourceManagerCanEnterClassificationStage(
  resource: Partial<Pick<ResourceManagerResourceInfo, "index_stage">>,
  runnableClassificationIds?: ReadonlySet<string>,
): boolean {
  const stage = resource.index_stage;
  const snapshot = stage?.fact_snapshot;
  if (
    snapshot === null ||
    snapshot === undefined ||
    stage?.receipts.facts?.status !== "completed" ||
    snapshot.classifications.length === 0
  ) {
    return false;
  }
  const effectiveStatuses = new Map<string, string>();
  for (const fact of snapshot.script_values) {
    effectiveStatuses.set(
      factKey(fact.item_id, fact.value.field_id),
      fact.value.status,
    );
  }
  for (const fact of snapshot.generated_values) {
    effectiveStatuses.set(
      factKey(fact.item_id, fact.value.field_id),
      fact.value.status,
    );
  }
  for (const fact of snapshot.human_overrides) {
    effectiveStatuses.set(
      factKey(fact.item_id, fact.value.field_id),
      fact.value.status,
    );
  }
  const classificationsResolved = snapshot.classifications.every(
    (classification) => {
      const effective =
        classification.human_override ?? classification.generated;
      return (
        effective.status === "known" && effective.classification_id !== null
      );
    },
  );
  const hasRunnableClassification =
    runnableClassificationIds === undefined ||
    snapshot.classifications.some((classification) => {
      const effective =
        classification.human_override ?? classification.generated;
      return (
        effective.classification_id !== null &&
        runnableClassificationIds.has(effective.classification_id)
      );
    });
  return (
    snapshot.required_facts.every((required) =>
      fieldStatusIsTerminal(
        effectiveStatuses.get(factKey(required.item_id, required.field_id)) ??
          "",
      ),
    ) &&
    classificationsResolved &&
    hasRunnableClassification
  );
}

export function resourceManagerRequiresFactReview(
  resource: Partial<Pick<ResourceManagerResourceInfo, "index_stage">>,
): boolean {
  const snapshot = resource.index_stage?.fact_snapshot;
  if (snapshot === null || snapshot === undefined) return false;
  const humanOverrides = new Map(
    snapshot.human_overrides.map((fact) => [
      factKey(fact.item_id, fact.value.field_id),
      fact,
    ]),
  );
  const availableFacts = new Set(
    [...snapshot.script_values, ...snapshot.generated_values].map((fact) =>
      factKey(fact.item_id, fact.value.field_id),
    ),
  );
  if (
    snapshot.required_facts.some(
      (required) =>
        !availableFacts.has(factKey(required.item_id, required.field_id)),
    )
  ) {
    return true;
  }
  if (
    snapshot.generated_values.some((generated) => {
      const effective =
        humanOverrides.get(
          factKey(generated.item_id, generated.value.field_id),
        ) ?? generated;
      return !factStatusPassesReview(
        effective.value.status,
        effective.value.field_id,
      );
    })
  ) {
    return true;
  }
  return snapshot.classifications.some((classification) => {
    const effective = classification.human_override ?? classification.generated;
    return effective.status !== "known" || effective.classification_id === null;
  });
}

export function resourceManagerReviewRowRequiresInput(
  resource: Partial<Pick<ResourceManagerResourceInfo, "index_stage">>,
  itemId: string | null,
): boolean {
  const snapshot = resource.index_stage?.fact_snapshot;
  if (snapshot === null || snapshot === undefined) return false;
  const humanOverrides = new Map(
    snapshot.human_overrides.map((fact) => [
      factKey(fact.item_id, fact.value.field_id),
      fact,
    ]),
  );
  const availableFacts = new Set(
    [...snapshot.script_values, ...snapshot.generated_values]
      .filter((fact) => fact.item_id === itemId)
      .map((fact) => factKey(fact.item_id, fact.value.field_id)),
  );
  if (
    snapshot.required_facts.some(
      (required) =>
        required.item_id === itemId &&
        !availableFacts.has(factKey(required.item_id, required.field_id)),
    )
  ) {
    return true;
  }
  if (
    snapshot.generated_values.some((generated) => {
      if (generated.item_id !== itemId) return false;
      const effective =
        humanOverrides.get(
          factKey(generated.item_id, generated.value.field_id),
        ) ?? generated;
      return !factStatusPassesReview(
        effective.value.status,
        effective.value.field_id,
      );
    })
  ) {
    return true;
  }
  return snapshot.classifications.some((classification) => {
    if (classification.item_id !== itemId) return false;
    const effective = classification.human_override ?? classification.generated;
    return effective.status !== "known" || effective.classification_id === null;
  });
}

export function resourceManagerReviewRowRequiresInputWithDraft(
  resource: Partial<
    Pick<ResourceManagerResourceInfo, "entry_id" | "index_stage">
  >,
  itemId: string | null,
  draft: ResourceReviewDraftItem | undefined,
): boolean {
  const snapshot = resource.index_stage?.fact_snapshot;
  if (snapshot === null || snapshot === undefined) return false;
  const humanOverrides = new Map(
    snapshot.human_overrides.map((fact) => [
      factKey(fact.item_id, fact.value.field_id),
      fact,
    ]),
  );
  const availableFacts = new Set(
    [...snapshot.script_values, ...snapshot.generated_values]
      .filter((fact) => fact.item_id === itemId)
      .map((fact) => fact.value.field_id),
  );
  for (const required of snapshot.required_facts) {
    if (required.item_id !== itemId) continue;
    const fieldDraft = draft?.fieldDrafts[required.field_id];
    if (fieldDraft !== undefined) {
      if (
        !reviewFieldDraftIsComplete(
          fieldDraft,
          resourceFactFieldAllowsNotAvailable(required.field_id),
        )
      )
        return true;
      continue;
    }
    if (!availableFacts.has(required.field_id)) {
      return true;
    }
  }
  for (const generated of snapshot.generated_values) {
    if (generated.item_id !== itemId) continue;
    const fieldDraft = draft?.fieldDrafts[generated.value.field_id];
    if (fieldDraft !== undefined) {
      if (
        !reviewFieldDraftIsComplete(
          fieldDraft,
          resourceFactFieldAllowsNotAvailable(generated.value.field_id),
        )
      )
        return true;
      continue;
    }
    const effective =
      humanOverrides.get(
        factKey(generated.item_id, generated.value.field_id),
      ) ?? generated;
    if (
      !factStatusPassesReview(effective.value.status, effective.value.field_id)
    ) {
      return true;
    }
  }
  const classification = snapshot.classifications.find(
    (candidate) => candidate.item_id === itemId,
  );
  if (classification === undefined) return itemId !== null;
  if (draft?.classificationTouched === true) {
    return draft.classificationId === null;
  }
  const effective = classification.human_override ?? classification.generated;
  return effective.status !== "known" || effective.classification_id === null;
}

function nonEmptyStrings(value: unknown): string[] {
  if (typeof value === "string") {
    const normalized = value.trim();
    return normalized === "" ? [] : [normalized];
  }
  if (!Array.isArray(value)) return [];
  return value.flatMap(nonEmptyStrings);
}

function uniqueStrings(
  ...collections: readonly (readonly string[])[]
): string[] {
  const result: string[] = [];
  const seen = new Set<string>();
  for (const collection of collections) {
    for (const value of collection) {
      const normalized = value.trim();
      if (normalized === "" || seen.has(normalized)) continue;
      seen.add(normalized);
      result.push(normalized);
    }
  }
  return result;
}

function itemCompatibilityRecord(
  item: ResourceManagerResourceItem,
): Readonly<Record<string, unknown>> {
  return item as unknown as Readonly<Record<string, unknown>>;
}

export function resourceItemIndexingNote(
  item: ResourceManagerResourceItem,
): string {
  const value = itemCompatibilityRecord(item).indexing_note;
  return typeof value === "string" ? value : "";
}

export function resourceItemIndexingNoteIsValid(value: string): boolean {
  return (
    !value.includes("\0") && new TextEncoder().encode(value).length <= 8_192
  );
}

export function resourceItemIndexingNoteUpdateRequest(
  resource: Pick<
    ResourceManagerResourceInfo,
    "entry_id" | "index_document_revision"
  >,
  item: Pick<ResourceManagerResourceItem, "item_id">,
  indexingNote: string,
): ResourceItemIndexingNoteUpdateRequest {
  return {
    entry_id: resource.entry_id,
    item_id: item.item_id,
    expected_document_revision: resource.index_document_revision,
    indexing_note: indexingNote,
  };
}

function itemSemanticCompatibilityRecord(
  item: ResourceManagerResourceItem,
): Readonly<Record<string, unknown>> {
  return item.llm_semantics as unknown as Readonly<Record<string, unknown>>;
}

function itemNamesCompatibilityRecord(
  item: ResourceManagerResourceItem,
): Readonly<Record<string, unknown>> {
  const names = itemSemanticCompatibilityRecord(item).names;
  return typeof names === "object" && names !== null && !Array.isArray(names)
    ? (names as Readonly<Record<string, unknown>>)
    : {};
}

function effectiveItemFactValues(
  resource: ResourceManagerResourceInfo,
  itemId: string,
  fieldIds: readonly string[],
): string[] {
  const snapshot = resource.index_stage.fact_snapshot;
  if (snapshot === null) return [];
  const wanted = new Set(fieldIds);
  const effective = new Map<string, ResourceIndexFieldValue>();
  for (const fact of snapshot.script_values) {
    if (fact.item_id === itemId && wanted.has(fact.value.field_id)) {
      effective.set(fact.value.field_id, fact.value);
    }
  }
  for (const fact of snapshot.generated_values) {
    if (fact.item_id === itemId && wanted.has(fact.value.field_id)) {
      effective.set(fact.value.field_id, fact.value);
    }
  }
  for (const fact of snapshot.human_overrides) {
    if (fact.item_id === itemId && wanted.has(fact.value.field_id)) {
      effective.set(fact.value.field_id, fact.value);
    }
  }
  return fieldIds.flatMap((fieldId) => {
    const value = effective.get(fieldId);
    return value !== undefined && value.status === "known"
      ? nonEmptyStrings(value.values)
      : [];
  });
}

function sourceRefLabel(relativeRef: string): string {
  const normalized = relativeRef.replaceAll("\\", "/").replace(/\/+$/, "");
  if (normalized === "" || normalized === ".") return "";
  return normalized.split("/").at(-1)?.trim() ?? "";
}

export function resourceItemIdentity(
  resource: ResourceManagerResourceInfo,
  item: ResourceManagerResourceItem,
): ResourceItemIdentity {
  const itemRecord = itemCompatibilityRecord(item);
  const semantics = itemSemanticCompatibilityRecord(item);
  const names = itemNamesCompatibilityRecord(item);
  const sourceNames = uniqueStrings(
    nonEmptyStrings(itemRecord.source_labels),
    effectiveItemFactValues(resource, item.item_id, [
      "script.item_source_names",
      "fact.source_names",
      "item.source_names",
    ]),
    item.source_refs.map((source) => sourceRefLabel(source.relative_ref)),
  );
  const originRegions = uniqueStrings(
    nonEmptyStrings(names.origin_regions),
    nonEmptyStrings(semantics.origin_regions),
    effectiveItemFactValues(resource, item.item_id, [
      "fact.origin_regions",
      "item.origin_regions",
      "origin_regions",
    ]),
  );
  const officialOriginalNames = uniqueStrings(
    nonEmptyStrings(names.official_original_names),
    nonEmptyStrings(semantics.official_original_names),
    effectiveItemFactValues(resource, item.item_id, [
      "fact.official_original_names",
      "item.official_original_names",
      "official_original_names",
    ]),
  );
  const translatedNames = uniqueStrings(
    nonEmptyStrings(names.translated_names),
    nonEmptyStrings(semantics.translated_names),
    effectiveItemFactValues(resource, item.item_id, [
      "fact.translated_names",
      "item.translated_names",
      "translated_names",
    ]),
  );
  const chineseNames = uniqueStrings(
    nonEmptyStrings(names.chinese_names),
    nonEmptyStrings(semantics.chinese_names),
    effectiveItemFactValues(resource, item.item_id, [
      "fact.chinese_names",
      "item.chinese_names",
      "chinese_names",
    ]),
  );
  const englishNames = uniqueStrings(
    nonEmptyStrings(names.english_names),
    nonEmptyStrings(semantics.english_names),
    effectiveItemFactValues(resource, item.item_id, [
      "fact.english_names",
      "item.english_names",
      "english_names",
    ]),
  );
  const allTranslatedNames = uniqueStrings(
    translatedNames,
    chineseNames,
    englishNames,
  );
  const aliases = uniqueStrings(
    nonEmptyStrings(names.aliases),
    nonEmptyStrings(semantics.aliases),
    effectiveItemFactValues(resource, item.item_id, [
      "fact.aliases",
      "item.aliases",
      "aliases",
    ]),
  );
  const editionIdentifiers = uniqueStrings(
    nonEmptyStrings(names.edition_and_version_labels),
    nonEmptyStrings(semantics.edition_and_version_labels),
    nonEmptyStrings(semantics.edition_identifiers),
    effectiveItemFactValues(resource, item.item_id, [
      "fact.edition_identifiers",
      "item.edition_identifiers",
      "edition_identifiers",
    ]),
  );
  return {
    sourceNames,
    originRegions,
    officialOriginalNames,
    translatedNames: allTranslatedNames,
    chineseNames,
    englishNames,
    aliases,
    editionIdentifiers,
    displayName:
      allTranslatedNames[0] ??
      officialOriginalNames[0] ??
      englishNames[0] ??
      sourceNames[0] ??
      nonEmptyStrings(semantics.name)[0] ??
      item.item_id ??
      "暂无",
  };
}

function reviewDraftValues(
  fallback: readonly string[],
  draft: ResourceReviewFieldDraft | undefined,
): readonly string[] {
  if (draft === undefined) return fallback;
  if (draft.status === "not_available") return [];
  const value = draft.value.trim();
  if (value === "") return [];
  try {
    const parsed = JSON.parse(value) as unknown;
    return nonEmptyStrings(parsed);
  } catch {
    return [value];
  }
}

function resourceItemIdentityWithReviewDraft(
  resource: ResourceManagerResourceInfo,
  item: ResourceManagerResourceItem,
  draft: ResourceReviewDraftItem | undefined,
): ResourceItemIdentity {
  const identity = resourceItemIdentity(resource, item);
  const originRegions = reviewDraftValues(
    identity.originRegions,
    draft?.fieldDrafts["fact.origin_regions"],
  );
  const officialOriginalNames = reviewDraftValues(
    identity.officialOriginalNames,
    draft?.fieldDrafts["fact.official_original_names"],
  );
  const translatedNames = reviewDraftValues(
    identity.translatedNames,
    draft?.fieldDrafts["fact.translated_names"],
  );
  const chineseNames = reviewDraftValues(
    identity.chineseNames,
    draft?.fieldDrafts["fact.chinese_names"],
  );
  const englishNames = reviewDraftValues(
    identity.englishNames,
    draft?.fieldDrafts["fact.english_names"],
  );
  const aliases = reviewDraftValues(
    identity.aliases,
    draft?.fieldDrafts["fact.aliases"],
  );
  const editionIdentifiers = reviewDraftValues(
    identity.editionIdentifiers,
    draft?.fieldDrafts["fact.edition_identifiers"],
  );
  return {
    ...identity,
    originRegions,
    officialOriginalNames,
    translatedNames,
    chineseNames,
    englishNames,
    aliases,
    editionIdentifiers,
    displayName:
      translatedNames[0] ??
      chineseNames[0] ??
      officialOriginalNames[0] ??
      englishNames[0] ??
      identity.sourceNames[0] ??
      item.item_id,
  };
}

function reviewFieldDraftDisplay(draft: ResourceReviewFieldDraft): string {
  if (draft.status === "not_available") return "暂无";
  const value = draft.value.trim();
  if (value === "") return "待填写";
  try {
    const parsed = JSON.parse(value) as unknown;
    return Array.isArray(parsed)
      ? nonEmptyStrings(parsed).join("、") || "待填写"
      : typeof parsed === "string"
        ? parsed
        : JSON.stringify(parsed);
  } catch {
    return value;
  }
}

function resourceIndexReviewFieldSummaries(
  unit: ResourceIndexReviewFactUnitView,
  itemId: string | null,
  draft: ResourceReviewDraftItem | undefined,
): readonly ResourceIndexReviewFieldSummary[] {
  const contracts = (unit.frozen_schema?.field_contracts ?? []).filter(
    (contract) =>
      resourceIndexReviewFieldIsVisible(contract.field_id) &&
      (itemId === null
        ? contract.scope === "package"
        : contract.scope === "item"),
  );
  const fieldIds =
    contracts.length > 0
      ? contracts.map((contract) => contract.field_id)
      : [
          ...new Set(
            [
              ...unit.fact_snapshot.required_facts
                .filter((required) => required.item_id === itemId)
                .map((required) => required.field_id),
              ...unit.fact_snapshot.generated_values
                .filter((fact) => fact.item_id === itemId)
                .map((fact) => fact.value.field_id),
              ...unit.fact_snapshot.human_overrides
                .filter((fact) => fact.item_id === itemId)
                .map((fact) => fact.value.field_id),
            ].sort(),
          ),
        ].filter(resourceIndexReviewFieldIsVisible);
  const names = new Map(
    contracts.map((contract) => [contract.field_id, contract.display_name]),
  );
  const notAvailableRules = new Map(
    contracts.map((contract) => [
      contract.field_id,
      reviewFieldContractAllowsNotAvailable(contract),
    ]),
  );
  const cardinalities = new Map(
    contracts.map((contract) => [contract.field_id, contract.cardinality]),
  );
  const effective = new Map<string, ResourceIndexFieldValue>();
  for (const fact of unit.fact_snapshot.generated_values) {
    if (fact.item_id === itemId) effective.set(fact.value.field_id, fact.value);
  }
  for (const fact of unit.fact_snapshot.human_overrides) {
    if (fact.item_id === itemId) effective.set(fact.value.field_id, fact.value);
  }
  return fieldIds.map((fieldId) => {
    const cardinality =
      cardinalities.get(fieldId) ??
      resourceFactFieldCardinality({ field_id: fieldId });
    const notAvailableAllowed =
      notAvailableRules.get(fieldId) ??
      resourceFactFieldAllowsNotAvailable(fieldId);
    const fieldDraft = draft?.fieldDrafts[fieldId];
    if (fieldDraft !== undefined) {
      const complete = reviewFieldDraftIsComplete(
        fieldDraft,
        notAvailableAllowed,
      );
      return {
        fieldId,
        displayName: names.get(fieldId) ?? fieldId,
        cardinality,
        status: complete ? fieldDraft.status : "unknown",
        value: reviewFieldDraftDisplay(fieldDraft),
        editorValue:
          fieldDraft.status === "not_available"
            ? ""
            : factDraftEditorValue(fieldDraft.value, cardinality),
        requiresInput: !complete,
        notAvailableAllowed,
      };
    }
    const value = effective.get(fieldId);
    return {
      fieldId,
      displayName: names.get(fieldId) ?? fieldId,
      cardinality,
      status: value?.status ?? "unknown",
      value:
        value === undefined
          ? fieldId === "fact.series"
            ? "暂无"
            : "待填写"
          : factValueDisplay(value),
      editorValue:
        value === undefined || value.status !== "known"
          ? ""
          : factDraftValue(value, cardinality),
      requiresInput:
        value === undefined ||
        !factStatusPassesReview(value.status, fieldId) ||
        (value.status === "not_available" && !notAvailableAllowed),
      notAvailableAllowed,
    };
  });
}

function sourceRefParent(relativeRef: string): string {
  const normalized = relativeRef
    .replaceAll("\\", "/")
    .replace(/^\.\/+/, "")
    .replace(/\/+$/, "");
  if (normalized === "" || normalized === "." || !normalized.includes("/")) {
    return "";
  }
  return normalized.slice(0, normalized.lastIndexOf("/")).trim();
}

export function resourceItemContainmentLabel(
  item: ResourceManagerResourceItem | null,
): string {
  if (item === null) return "资源包";
  const containingGroup = nonEmptyStrings(
    itemCompatibilityRecord(item).containing_group,
  )[0];
  if (containingGroup !== undefined) return containingGroup;
  const parents = uniqueStrings(
    item.source_refs.map((source) => sourceRefParent(source.relative_ref)),
  );
  if (parents.length === 0) return "资源包根目录";
  return parents.length === 1 ? (parents[0] as string) : "多个包含位置";
}

function sourceExtension(item: ResourceManagerResourceItem): string | null {
  const labels = uniqueStrings(
    nonEmptyStrings(itemCompatibilityRecord(item).source_labels),
    item.source_refs.map((source) => sourceRefLabel(source.relative_ref)),
  );
  const extensions = uniqueStrings(
    labels.flatMap((label) => {
      const dot = label.lastIndexOf(".");
      return dot > 0 && dot < label.length - 1
        ? [label.slice(dot).toLowerCase()]
        : [];
    }),
  );
  return extensions.length === 0 ? null : extensions.join("、");
}

export function resourceItemTechnicalSummary(
  item: ResourceManagerResourceItem,
): string {
  const technical = item.script_facts.lightweight_technical;
  const extension =
    technical?.file_extension === null ||
    technical?.file_extension === undefined
      ? sourceExtension(item)
      : `.${technical.file_extension}`;
  const values = [
    extension ?? "文件夹",
    technical?.file_size_bytes === null ||
    technical?.file_size_bytes === undefined
      ? ""
      : formatSize(technical.file_size_bytes),
  ];
  return values.filter((value) => value !== "").join(" · ");
}

function contentItemLocalFacts(resource: ResourceManagerResourceInfo, item: ResourceManagerResourceItem): ItemLocalFacts {
  const facts = item.script_facts;
  const technical = facts.lightweight_technical;
  const identity = resourceItemIdentity(resource, item);
  const sizes = localOverviewTechnicalSpecs(item);
  const metadata = resourceItemUserMetadata(resource, item.item_id);
  const rows: ItemLocalFacts = [
    ["资源包", resource.package_name],
    ["资源项标识", item.item_id],
    ["结构关系", resourceItemContainmentLabel(item)],
    ["本地来源", item.source_refs.map(({ relative_ref }) => relative_ref)],
    ["源名称", identity.sourceNames],
    ["格式（上次采集）", facts.detected_formats],
    ["文件大小（上次采集）", formatSize(technical?.file_size_bytes ?? facts.total_size_bytes)],
    ["修改时间（上次采集）", formatTime(technical?.modified_at_unix_ms ?? facts.modified_at_unix_ms)],
    ["图片规格（上次采集）", sizes.imageSpec],
    ["音频规格（上次采集）", sizes.audioSpec],
    ["视频规格（上次采集）", sizes.videoSpec],
    ["文档规格（上次采集）", sizes.documentSpec],
    ["归档规格（上次采集）", sizes.archiveSpec],
    ["软件规格（上次采集）", sizes.softwareSpec],
    ["凭证状态", resourceManagerSourceStatusLabel(resource)],
    ["人工展示名称", metadata?.display_name ?? ""],
    ["人工标签", metadata?.tags ?? []],
    ["索引补充要求", resourceItemIndexingNote(item)],
  ];
  return rows.filter(([, value]) => value.length > 0);
}

function structureSourceBlocker(resource: ResourceManagerResourceInfo): string | null {
  if (resource.source_issue !== null || resource.status === 6) return resourceManagerSourceStatusLabel(resource);
  if ([1, 4, 7].includes(resource.status)) return "已有未结束的结构判断任务";
  return null;
}

function sameStructureScope(shown: ResourceCatalogView, current: ResourceCatalogView, selected: ReadonlySet<string>): boolean {
  if (shown.scope.scan_scope_id !== current.scope.scan_scope_id || current.credentialReadPending) return false;
  const before = shown.resources.filter(({ entry_id }) => selected.size === 0 || selected.has(entry_id));
  const after = current.resources.filter(({ entry_id }) => selected.size === 0 || selected.has(entry_id));
  if (before.length !== after.length || (selected.size !== 0 && before.length !== selected.size)) return false;
  const byEntry = new Map(after.map((resource) => [resource.entry_id, resource]));
  return before.every((resource) => {
    const next = byEntry.get(resource.entry_id);
    return next?.resource_id === resource.resource_id && next.record_revision === resource.record_revision &&
      next.credential_revision === resource.credential_revision && next.source_issue === resource.source_issue &&
      next.credential_absolute_path === resource.credential_absolute_path;
  });
}

function stage1DirectAcceptedFieldValue(
  item: ResourceManagerResourceItem,
  fieldId: string,
): unknown | undefined {
  const raw = item.llm_semantics.pipeline_fields?.[fieldId];
  if (typeof raw !== "object" || raw === null || Array.isArray(raw)) {
    return undefined;
  }
  const field = raw as Readonly<Record<string, unknown>>;
  return field.field_id === fieldId && field.status === "value"
    ? field.value
    : undefined;
}

function formatResourceFactCellValue(value: unknown): string {
  if (Array.isArray(value)) {
    return value
      .map(formatResourceFactCellValue)
      .filter((entry) => entry !== "")
      .join("、");
  }
  if (typeof value === "object" && value !== null) {
    const record = value as Readonly<Record<string, unknown>>;
    const name = [
      record.name,
      record.object_name,
      record.label,
      record.identifier,
      record.value,
    ].find(
      (entry): entry is string =>
        typeof entry === "string" && entry.trim() !== "",
    );
    if (name !== undefined) {
      const qualifiers = [
        record.language,
        record.translation_kind,
        record.name_kind,
        record.role,
        record.identifier_kind,
      ].filter(
        (entry): entry is string =>
          typeof entry === "string" && entry.trim() !== "",
      );
      return qualifiers.length === 0
        ? name
        : `${name}（${uniqueStrings(qualifiers).join(" · ")}）`;
    }
  }
  return formatResourcePipelineFieldValue(value);
}

function resourceFactValueStrings(value: unknown): string[] {
  if (Array.isArray(value)) {
    return value.flatMap(resourceFactValueStrings);
  }
  const formatted = formatResourceFactCellValue(value).trim();
  return formatted === "" ? [] : [formatted];
}

function resourceItemFactValues(
  resource: ResourceManagerResourceInfo,
  itemId: string,
  fieldId: string,
): string[] {
  const item = resource.items.find((candidate) => candidate.item_id === itemId);
  if (item !== undefined) {
    const directValue = stage1DirectAcceptedFieldValue(item, fieldId);
    if (directValue !== undefined) {
      return resourceFactValueStrings(directValue);
    }
  }
  const snapshot = resource.index_stage.fact_snapshot;
  if (snapshot === null) return [];
  const entries = [
    ...snapshot.generated_values,
    ...snapshot.human_overrides,
  ].filter(
    (entry) => entry.item_id === itemId && entry.value.field_id === fieldId,
  );
  const value = entries.at(-1)?.value;
  return value?.status === "known"
    ? value.values.flatMap(resourceFactValueStrings)
    : [];
}

export function resourceItemFactDisplay(
  resource: ResourceManagerResourceInfo,
  itemId: string,
  fieldId: string,
): string {
  return resourceItemFactValues(resource, itemId, fieldId).join("、");
}

/**
 * Prefer current authoritative fact fields and fall back to the legacy
 * semantic creator projection when the typed fields are absent.
 */
export function resourceAuthorDisplay(
  resource: ResourceManagerResourceInfo,
  itemId: string | null = null,
): string {
  const values: string[] = [];
  const packageCreators = resource.llm_semantics?.creators ?? [];
  values.push(...packageCreators);
  if (itemId !== null) {
    const item = resource.items.find(
      (candidate) => candidate.item_id === itemId,
    );
    if (item !== undefined) {
      const itemCreators = item.llm_semantics?.creators ?? [];
      const authoritativeCreators = [
        "identity.responsible_entities",
        "fact.creators",
      ].flatMap((fieldId) => resourceItemFactValues(resource, itemId, fieldId));
      values.push(
        ...(authoritativeCreators.length > 0
          ? authoritativeCreators
          : itemCreators),
      );
    }
  }
  return uniqueStrings(values).join(" ") || "—";
}

function resourceStage2Admissions(
  resource: ResourceManagerResourceInfo,
): readonly ResourceManagerStage2ItemAdmission[] {
  return resource.stage2_admissions ?? [];
}

function resourceStage2ItemAdmission(
  resource: ResourceManagerResourceInfo,
  itemId: string,
): ResourceManagerStage2ItemAdmission | null {
  return (
    resourceStage2Admissions(resource).find(
      (admission) => admission.item_id === itemId,
    ) ?? null
  );
}

export function resourceManagerItemStatus(
  resource: ResourceManagerResourceInfo,
  itemId: string | null = null,
): LocalResourceRowStatus {
  return localResourceRowStatus(resource, itemId);
}

function resourceControlPlaneSlotStatus(
  state: ResourceControlPlaneSummary["facts_state"],
): ResourceItemStageStatus {
  switch (state) {
    case "published":
      return { label: "已发布", tone: "normal" };
    case "not_applicable":
      return { label: "不适用", tone: "muted" };
    case "review":
      return { label: "待审核", tone: "pending" };
    case "queued":
      return { label: "排队中", tone: "pending" };
    case "running":
      return { label: "执行中", tone: "pending" };
    case "waiting":
      return { label: "等待中", tone: "pending" };
    case "publishing":
      return { label: "发布中", tone: "pending" };
    case "missing":
      return { label: "未开始", tone: "muted" };
    case "returned":
      return { label: "已退回", tone: "danger" };
    case "rejected":
      return { label: "已驳回", tone: "danger" };
    case "stale":
      return { label: "已过期", tone: "danger" };
    case "integrity_blocked":
      return { label: "完整性阻断", tone: "danger" };
    case "failed":
      return { label: "失败", tone: "danger" };
    case "cancelled":
      return { label: "已取消", tone: "danger" };
  }
}

export function resourceItemStageStatuses(
  summary?: ResourceControlPlaneSummary,
  itemId: string | null = null,
  detail: ResourceControlPlaneDetail | null = null,
): Readonly<{
  facts: ResourceItemStageStatus;
  information: ResourceItemStageStatus;
  knowledge: ResourceItemStageStatus;
}> {
  if (summary === undefined) {
    const unavailable = { label: "等待控制面", tone: "muted" } as const;
    return {
      facts: unavailable,
      information: unavailable,
      knowledge: unavailable,
    };
  }
  const informationTask =
    itemId === null ? undefined : resourceStage2TaskForItem(detail, itemId);
  const facts = resourceControlPlaneSlotStatus(summary.facts_state);
  const information =
    informationTask === undefined
      ? resourceControlPlaneSlotStatus(summary.information_state)
      : resourceTaskStageStatus(informationTask);
  const knowledge = resourceControlPlaneSlotStatus(summary.knowledge_state);
  return {
    facts: { ...facts, label: `资源级 · ${facts.label}` },
    information:
      informationTask === undefined
        ? { ...information, label: `资源汇总 · ${information.label}` }
        : information,
    knowledge: { ...knowledge, label: `资源级 · ${knowledge.label}` },
  };
}

export function resourceStage2TaskForItem(
  detail: ResourceControlPlaneDetail | null,
  itemId: string,
): ResourceTaskProjection | undefined {
  return detail?.tasks
    .filter(
      (task) =>
        task.stage === "stage2" &&
        task.subject.kind === "item" &&
        task.subject.item_id === itemId,
    )
    .sort(
      (left, right) =>
        right.generation - left.generation ||
        right.source_revision - left.source_revision ||
        right.updated_at_unix_ms - left.updated_at_unix_ms,
    )[0];
}

export function resourceStage2ItemHasActiveTask(
  detail: ResourceControlPlaneDetail | null,
  itemId: string,
): boolean {
  const task = resourceStage2TaskForItem(detail, itemId);
  return (
    task !== undefined &&
    ["queued", "running", "waiting", "cancelling", "publishing"].includes(
      task.state,
    )
  );
}

export function resourceStage2ItemBlocksStart(
  detail: ResourceControlPlaneDetail | null,
  itemId: string,
): boolean {
  const task = resourceStage2TaskForItem(detail, itemId);
  return (
    task !== undefined &&
    (task.state === "published" ||
      ["queued", "running", "waiting", "cancelling", "publishing"].includes(
        task.state,
      ))
  );
}

function resourceTaskStageStatus(
  task: ResourceTaskProjection,
): ResourceItemStageStatus {
  switch (task.state) {
    case "published":
      return { label: "已发布", tone: "normal" };
    case "queued":
      return { label: "排队中", tone: "pending" };
    case "running":
      return { label: "执行中", tone: "pending" };
    case "waiting":
      return { label: "等待中", tone: "pending" };
    case "cancelling":
      return { label: "正在取消", tone: "pending" };
    case "review":
      return { label: "待审核", tone: "pending" };
    case "publishing":
      return { label: "发布中", tone: "pending" };
    case "failed":
      return { label: "失败", tone: "danger" };
    case "cancelled":
      return { label: "已取消", tone: "danger" };
    case "stale":
      return { label: "已过期", tone: "danger" };
  }
}

function stage1DirectPromptEditForTemplate(
  template: ResourceStage1DirectPromptTemplateView,
): ResourceStage1DirectPromptTemplateEditView {
  return {
    prompt_id: template.prompt_id,
    expected_version: template.version,
    task_template: template.task_template,
  };
}

export function stage1DirectPromptDraftsForCatalog(
  catalog: ResourceStage1DirectPromptCatalogView | null,
  previousCatalog: ResourceStage1DirectPromptCatalogView | null,
  current: Readonly<Record<string, ResourceStage1DirectPromptTemplateEditView>>,
): Record<string, ResourceStage1DirectPromptTemplateEditView> {
  const previousById = new Map(
    (previousCatalog?.templates ?? []).map((template) => [
      template.prompt_id,
      template,
    ]),
  );
  return Object.fromEntries(
    (catalog?.templates ?? []).map((template) => {
      const previous = previousById.get(template.prompt_id);
      const draft = current[template.prompt_id];
      const serverTemplateUnchanged =
        previous !== undefined &&
        previous.version === template.version &&
        previous.content_sha256 === template.content_sha256 &&
        previous.task_template === template.task_template;
      return [
        template.prompt_id,
        serverTemplateUnchanged && draft !== undefined
          ? draft
          : stage1DirectPromptEditForTemplate(template),
      ];
    }),
  );
}

export function stage1DirectPromptEditDiffers(
  template: ResourceStage1DirectPromptTemplateView,
  draft: ResourceStage1DirectPromptTemplateEditView,
): boolean {
  return (
    draft.expected_version !== template.version ||
    draft.task_template !== template.task_template
  );
}

export function resourceStage1DirectPromptUtf8ByteLength(
  value: string,
): number {
  return new TextEncoder().encode(value).byteLength;
}

export function stage1DirectPromptEditIsValid(
  edit: ResourceStage1DirectPromptTemplateEditView,
): boolean {
  return (
    edit.prompt_id.trim() !== "" &&
    Number.isInteger(edit.expected_version) &&
    edit.expected_version > 0 &&
    edit.task_template.trim() !== "" &&
    !edit.task_template.includes("\0") &&
    resourceStage1DirectPromptUtf8ByteLength(edit.task_template) <= 24 * 1024
  );
}

export type ResourceClassificationPipelineOption = Readonly<{
  classificationId: string;
  label: string;
  pipelineId: string | null;
  pipelineVersion: number | null;
}>;

export function resourceClassificationPipelineOptions(
  catalog: ResourceIndexPipelineCatalog | null,
  classifications?: readonly {
    classification_id: string;
    display_name: string;
  }[],
): ResourceClassificationPipelineOption[] {
  const options = new Map<string, ResourceClassificationPipelineOption>();
  for (const pipeline of catalog?.pipelines ?? []) {
    if (pipeline.role !== "resource_item") continue;
    const classificationId = pipeline.applicability.classification_id;
    const previous = options.get(classificationId);
    if (
      previous !== undefined &&
      previous.pipelineVersion !== null &&
      previous.pipelineVersion >= pipeline.pipeline_version
    ) {
      continue;
    }
    options.set(classificationId, {
      classificationId,
      label: pipeline.applicability.display_name,
      pipelineId: pipeline.pipeline_id,
      pipelineVersion: pipeline.pipeline_version,
    });
  }
  for (const classification of classifications ?? []) {
    const registered = options.get(classification.classification_id);
    options.set(classification.classification_id, {
      classificationId: classification.classification_id,
      label: classification.display_name,
      pipelineId: registered?.pipelineId ?? null,
      pipelineVersion: registered?.pipelineVersion ?? null,
    });
  }
  return [...options.values()].sort(
    (left, right) =>
      left.label.localeCompare(right.label, "zh-CN") ||
      left.classificationId.localeCompare(right.classificationId),
  );
}

function humanFactProvenance(): ResourceIndexFactProvenance {
  return {
    kind: "human_override",
    producer_id: "resource.manager.ui",
    run_id: null,
    model_ref: null,
    source_urls: [],
    recorded_at_unix_ms: Date.now(),
  };
}

export function resourceManagerFactPatchRequest(
  resource: Pick<
    ResourceManagerResourceInfo,
    "entry_id" | "index_document_revision" | "index_stage"
  >,
  fieldOverrides: ResourceIndexFactOverridePatch[],
  classificationOverrides: ResourceIndexClassificationOverridePatch[],
  itemInstructionUpdates: readonly ResourceIndexItemInstructionPatchView[] = [],
): ResourceIndexFactPatchRequest | null {
  const snapshot = resource.index_stage.fact_snapshot;
  if (
    snapshot === null ||
    resource.index_document_revision === null ||
    fieldOverrides.length +
      classificationOverrides.length +
      itemInstructionUpdates.length ===
      0
  ) {
    return null;
  }
  return {
    entry_id: resource.entry_id,
    precondition: {
      target_type: "yichen.resource_index.fact_snapshot",
      target_id: resource.entry_id,
      expected_revision: snapshot.revision,
    },
    expected_document_revision: resource.index_document_revision,
    expected_generation: snapshot.generation,
    field_overrides: fieldOverrides,
    classification_overrides: classificationOverrides,
    item_instruction_updates: itemInstructionUpdates,
  } as unknown as ResourceIndexFactPatchRequest;
}

export function ResourceItemFactRerunAction({
  resource,
  item,
  busy,
  disabledReason = null,
  onRerun,
}: Readonly<{
  resource: Pick<ResourceManagerResourceInfo, "items">;
  item: Pick<ResourceManagerResourceItem, "item_id" | "containing_group">;
  busy: boolean;
  disabledReason?: string | null;
  onRerun?: ((itemId: string) => void) | undefined;
}>) {
  const formalItemAvailable = resource.items.some(
    (candidate) => candidate.item_id === item.item_id,
  );
  const available = formalItemAvailable && disabledReason === null;
  return (
    <div className="resource-manager__item-actions">
      <button
        type="button"
        disabled={busy || !available || onRerun === undefined}
        title={
          available
            ? "通过所属资源包的标准流程，只重新索引这个资源项"
            : (disabledReason ??
              (formalItemAvailable
                ? "当前不能重新索引这个资源项"
                : "当前资源项不在正式结构中"))
        }
        onClick={() => onRerun?.(item.item_id)}
        {...effectAttributes("press_feedback")}
      >
        <RefreshCw size={14} aria-hidden="true" />
        重新索引此项
      </button>
    </div>
  );
}

function resourceItemClassification(
  resource: ResourceManagerResourceInfo,
  itemId: string,
): string | null {
  const fact = resource.index_stage.fact_snapshot?.classifications.find(
    (classification) => classification.item_id === itemId,
  );
  return (
    (fact?.human_override ?? fact?.generated)?.classification_id ??
    resource.items.find((item) => item.item_id === itemId)?.llm_semantics
      .category ??
    null
  );
}

function identityListOrUnavailable(values: readonly string[]): string {
  return values.length === 0 ? "暂无" : values.join("、");
}

function relationRowSpans(relations: readonly string[]): number[] {
  const spans = relations.map(() => 0);
  for (let index = 0; index < relations.length; ) {
    let next = index + 1;
    while (next < relations.length && relations[next] === relations[index]) {
      next += 1;
    }
    spans[index] = next - index;
    index = next;
  }
  return spans;
}

export function resourceManagerPackageItemsForDisplay(
  resource: Pick<ResourceManagerResourceInfo, "items">,
): readonly ResourceManagerResourceItem[] {
  return [...resource.items].sort((left, right) => {
    const relationOrder = resourceItemContainmentLabel(left).localeCompare(
      resourceItemContainmentLabel(right),
      "zh-CN",
    );
    return relationOrder === 0
      ? left.item_id.localeCompare(right.item_id)
      : relationOrder;
  });
}

type LocalResourceTableRowProjection = Readonly<{
  resource: ResourceManagerResourceInfo;
  item: ResourceManagerResourceItem | null;
  itemId: string | null;
  containment: string;
  iconDescriptor: ReturnType<typeof resourceItemIconDescriptor> | null;
  name: string;
  responsible: string;
  tags: string;
  classificationId: string | null;
  status: LocalResourceRowStatus;
}>;

const localResourceTableRowProjectionCache = new WeakMap<
  ResourceManagerResourceInfo,
  readonly LocalResourceTableRowProjection[]
>();

export function localResourceTableRowProjections(
  resource: ResourceManagerResourceInfo,
): readonly LocalResourceTableRowProjection[] {
  const cached = localResourceTableRowProjectionCache.get(resource);
  if (cached !== undefined) return cached;
  const items = resourceManagerPackageItemsForDisplay(resource);
  const projected = (items.length === 0 ? [null] : items).map((item) => {
    if (item === null) {
      return {
        resource,
        item: null,
        itemId: null,
        containment: "",
        iconDescriptor: null,
        name: "",
        responsible: resourceAuthorDisplay(resource),
        tags: "",
        classificationId: null,
        status: localResourceRowStatus(resource, null),
      };
    }
    const containment = resourceItemContainmentLabel(item);
    return {
      resource,
      item,
      itemId: item.item_id,
      containment: containment === "资源包根目录" ? "" : containment,
      iconDescriptor: resourceItemIconDescriptor(
        null,
        resource.icon_descriptors_by_item_id?.[item.item_id],
      ),
      name: resourceManagerItemDisplayName(resource, item),
      responsible: resourceAuthorDisplay(resource, item.item_id),
      tags: uniqueStrings(
        item.llm_semantics.tags,
        resourceItemUserMetadata(resource, item.item_id)?.tags ?? [],
      ).join("、"),
      classificationId: resourceItemClassification(resource, item.item_id),
      status: localResourceRowStatus(resource, item.item_id),
    };
  });
  localResourceTableRowProjectionCache.set(resource, projected);
  return projected;
}

type ResourceIndexStatusMarkerKey =
  | "structure"
  | "facts"
  | "information"
  | "knowledge";

const RESOURCE_INDEX_STATUS_MARKERS: readonly Readonly<{
  key: ResourceIndexStatusMarkerKey;
  label: string;
}>[] = [
  { key: "structure", label: "结构判断" },
  { key: "facts", label: "事实索引" },
  { key: "information", label: "信息索引" },
  { key: "knowledge", label: "数据库索引" },
];

function resourceIndexStatusTone(
  resource: ResourceManagerResourceInfo,
  complete: boolean,
  receiptStatus: string | null = null,
): ResourceItemStageStatusTone {
  if (resource.source_issue !== null || resource.status === 5) return "danger";
  if (resource.update_detected === true) return "stale";
  if (complete) return "complete";
  if (receiptStatus === "failed" || receiptStatus === "blocked") {
    return "danger";
  }
  return "pending";
}

export function resourceIndexStatusMarkerCompletion(
  resource: ResourceManagerResourceInfo,
  itemId: string | null,
  key: ResourceIndexStatusMarkerKey,
): Readonly<{ complete: boolean; tone: ResourceItemStageStatusTone }> {
  if (key === "structure") {
    const complete = itemId === null
      ? resource.items.length > 0
      : resource.items.some((item) => item.item_id === itemId);
    return { complete, tone: complete ? "complete" : "pending" };
  }
  // A marker for an item must never be satisfied by a stale or foreign item
  // id returned by a previous catalog snapshot.
  const targetItems =
    itemId === null
      ? resource.items
      : resource.items.filter((item) => item.item_id === itemId);
  const itemIds = targetItems.map((item) => item.item_id);
  const hasItems = itemIds.length > 0;
  const stage = resource.index_stage;
  if (key === "facts") {
    const receipt = stage.receipts.facts;
    const snapshotItems = new Set(stage.fact_snapshot?.item_ids ?? []);
    const directAdmissions = resourceStage2Admissions(resource);
    const itemComplete = (candidate: string) => {
      const direct = resourceStage2ItemAdmission(resource, candidate);
      if (directAdmissions.length > 0) return direct?.status === "eligible";
      return receipt?.status === "completed" && snapshotItems.has(candidate);
    };
    const complete =
      hasItems && itemIds.every((candidate) => itemComplete(candidate));
    return {
      complete,
      tone: resourceIndexStatusTone(
        resource,
        complete,
        receipt?.status ?? null,
      ),
    };
  }
  if (key === "information") {
    const complete =
      itemId === null
        ? resource.information_indexed
        : resource.items.find((item) => item.item_id === itemId)
            ?.information_indexed === true;
    const receiptStatus = stage.receipts.classifications.some(
      (receipt) => receipt.status === "failed" || receipt.status === "blocked",
    )
      ? "failed"
      : null;
    return {
      complete,
      tone: resourceIndexStatusTone(resource, complete, receiptStatus),
    };
  }
  const complete =
    itemId === null
      ? resource.knowledge_indexed
      : resource.items.find((item) => item.item_id === itemId)
          ?.knowledge_indexed === true;
  return {
    complete,
    tone: resourceIndexStatusTone(resource, complete),
  };
}

function ResourceIndexStatusCell({
  resource,
  itemId,
}: Readonly<{
  resource: ResourceManagerResourceInfo;
  itemId: string | null;
}>) {
  return (
    <td className="resource-manager__index-status-cell">
      <ul className="resource-manager__index-status">
        {RESOURCE_INDEX_STATUS_MARKERS.filter(
          (marker) => marker.key !== "knowledge",
        ).map((marker) => {
          const status = resourceIndexStatusMarkerCompletion(
            resource,
            itemId,
            marker.key,
          );
          const stateLabel = status.complete ? "已完成" : "未完成";
          const label = `${stateLabel}${marker.label}`;
          return (
            <li
              key={marker.key}
              className={`resource-manager__index-status-marker resource-manager__index-status-marker--${status.tone}`}
              title={label}
              aria-label={label}
            >
              {status.complete ? "√" : "❌︎"}
            </li>
          );
        })}
      </ul>
    </td>
  );
}

export function resourceManagerStage1PackageSelections(
  resources: readonly Pick<
    ResourceManagerResourceInfo,
    "entry_id" | "record_revision" | "items"
  >[],
  selectedEntryIds: ReadonlySet<string>,
  selectedItemKeys: ReadonlySet<string>,
): readonly ResourceManagerStage1PackageSelection[] {
  return resources
    .filter((resource) => selectedEntryIds.has(resource.entry_id))
    .map((resource) => {
      const targetItemIds = resource.items
        .filter((item) =>
          selectedItemKeys.has(
            resourceItemSelectionKey(resource.entry_id, item.item_id),
          ),
        )
        .map((item) => item.item_id)
        .sort();
      return {
        entry_id: resource.entry_id,
        expected_revision: resource.record_revision,
        target_item_ids: targetItemIds,
      };
    })
    .sort((left, right) =>
      left.entry_id < right.entry_id
        ? -1
        : left.entry_id > right.entry_id
          ? 1
          : 0,
    );
}

export function resourceManagerStage2PackageSelections(
  resources: readonly Pick<
    ResourceManagerResourceInfo,
    "entry_id" | "record_revision" | "items"
  >[],
  selectedEntryIds: ReadonlySet<string>,
  selectedItemKeys: ReadonlySet<string>,
): readonly ResourceManagerStage2PackageSelection[] {
  return resourceManagerStage1PackageSelections(
    resources,
    selectedEntryIds,
    selectedItemKeys,
  );
}

export function resourceManagerStage2CandidateCount(
  resources: readonly (Pick<
    ResourceManagerResourceInfo,
    "entry_id" | "record_revision" | "items"
  > & {
    stage2_admissions: readonly ResourceManagerStage2ItemAdmission[];
  })[],
  selections: readonly ResourceManagerStage2PackageSelection[],
): number {
  const resourcesByEntry = new Map(
    resources.map((resource) => [resource.entry_id, resource] as const),
  );
  return selections.reduce((count, selection) => {
    const resource = resourcesByEntry.get(selection.entry_id);
    if (resource === undefined) return count;
    const explicitItems = new Set(selection.target_item_ids);
    return (
      count +
      (resource.stage2_admissions ?? []).filter((admission) => {
        if (explicitItems.size > 0 && !explicitItems.has(admission.item_id)) {
          return false;
        }
        return admission.status === "eligible";
      }).length
    );
  }, 0);
}

function ResourcePackageStructureHeading({
  resource,
  onOpenStructure,
}: Readonly<{
  resource: ResourceManagerResourceInfo;
  onOpenStructure?: (entryId: string) => void;
}>) {
  return (
    <div className="resource-manager__package-heading">
      <FolderTree size={16} aria-hidden="true" />
      <strong>{resource.package_name}</strong>
      <button
        type="button"
        className="resource-manager__structure-button"
        title={`调整 ${resource.package_name} 的资源结构`}
        aria-label={`调整 ${resource.package_name} 的资源结构`}
        disabled={onOpenStructure === undefined}
        onClick={() => onOpenStructure?.(resource.entry_id)}
        {...effectAttributes("press_feedback")}
      >
        <FolderTree size={15} aria-hidden="true" />
      </button>
    </div>
  );
}

async function openLocalIndexedResource(
  resourceUse: ReturnType<typeof createResourceUseCoordinator>,
  id: number,
  itemId: string,
): Promise<void> {
  try {
    const result = await resourceUse.use({ kind: "local", resource_id: id, item_id: itemId });
    publishNotification({
      source: "资源管理器",
      message: result.status === "unsupported"
        ? "当前软件不支持该格式文件的运用"
        : result.route === "browser"
          ? "已在浏览器打开"
          : result.route === "module"
            ? "已在对应资源模块打开"
            : "已在对应资源组件打开",
      level: result.status === "unsupported" ? "warning" : "info",
      durationMs: 4_000,
    });
  } catch {
    publishNotification({
      source: "资源管理器",
      message: "无法使用该资源，请检查文件是否存在或格式是否受支持。",
      level: "error",
      durationMs: 6_000,
    });
  }
}

export const ResourceManagerResourceTable = memo(
  function ResourceManagerResourceTable({
    resources,
    loading,
    runtime,
    selectedEntryIds = new Set(),
    selectedItemKeys = new Set(),
    wholePackageEntryIds = selectedEntryIds,
    classificationOptionLabels,
    onOpenComponent,
    onView,
    onSelectionChange = () => undefined,
    onItemSelectionChange = () => undefined,
    onOpenStructure,
    onClassificationChange,
  }: Readonly<{
    resources: readonly ResourceManagerResourceInfo[];
    loading: boolean;
    runtime?: ResourceManagerRuntimePort;
    selectedEntryIds?: ReadonlySet<string>;
    selectedItemKeys?: ReadonlySet<string>;
    wholePackageEntryIds?: ReadonlySet<string>;
    controlPlaneSummaries?: ReadonlyMap<number, ResourceControlPlaneSummary>;
    controlPlaneDetails?: ReadonlyMap<number, ResourceControlPlaneDetail>;
    classificationOptionLabels: ReadonlyMap<string, string>;
    onOpenComponent?: ExternalComponentOpenPort;
    onAllSelectionChange?: (checked: boolean) => void;
    onSelectionChange?: (entryId: string, checked: boolean) => void;
    onItemSelectionChange?: (
      entryId: string,
      itemId: string,
      checked: boolean,
    ) => void;
    onView: (target: ResourceDetailTarget) => void;
    onOpenStructure?: (entryId: string) => void;
    onClassificationChange?: (
      resource: ResourceManagerResourceInfo,
      itemId: string,
      classificationId: string | null,
    ) => void;
  }>) {
    const [searchDraft, setSearchDraft] = useState("");
    const [searchTerm, setSearchTerm] = useState("");
    const resourceUse = useMemo(
      () => createResourceUseCoordinator(onOpenComponent),
      [onOpenComponent],
    );
    const visibleResources = useMemo(() => {
      const keyword = searchTerm.trim().toLocaleLowerCase();
      if (keyword === "") return resources;
      return resources.filter((resource) => {
        if (
          resource.package_name.toLocaleLowerCase().includes(keyword) ||
          resource.entry_id.toLocaleLowerCase().includes(keyword)
        ) {
          return true;
        }
        return resource.items.some((item) =>
          [
            item.item_id,
            item.containing_group ?? "",
            item.indexing_note,
            ...item.source_labels,
          ].some((value) => value.toLocaleLowerCase().includes(keyword)),
        );
      });
    }, [resources, searchTerm]);

    const totalItemCount = resources.reduce(
      (count, resource) => count + resource.items.length,
      0,
    );
    const visibleItemCount = visibleResources.reduce(
      (count, resource) => count + resource.items.length,
      0,
    );
    const page = useResourceTablePages(visibleResources, {
      scope: searchTerm,
      countItems: (resource) => resource.items.length,
    });
    const visiblePackageEntryIds = visibleResources.map(
      (resource) => resource.entry_id,
    );
    const visibleSelectionCount = visiblePackageEntryIds.length;
    const allVisiblePackagesWholeSelected =
      visibleSelectionCount > 0 &&
      visiblePackageEntryIds.every((entryId) =>
        wholePackageEntryIds.has(entryId),
      );
    const someVisiblePackageSelection = visiblePackageEntryIds.some((entryId) =>
      selectedEntryIds.has(entryId),
    );
    const visiblePackageSelectionMixed =
      someVisiblePackageSelection && !allVisiblePackagesWholeSelected;
    const visibleItemKeys = visibleResources.flatMap((resource) =>
      resource.items.map((item) =>
        resourceItemSelectionKey(resource.entry_id, item.item_id),
      ),
    );
    const allVisibleItemsSelected =
      visibleItemKeys.length > 0 &&
      visibleItemKeys.every((key) => selectedItemKeys.has(key));
    const someVisibleItemsSelected = visibleItemKeys.some((key) =>
      selectedItemKeys.has(key),
    );
    const visibleItemSelectionMixed =
      someVisibleItemsSelected && !allVisibleItemsSelected;
    return (
      <div className="resource-manager__table-wrap">
        <search className="resource-manager__table-search">
          <input
            value={searchDraft}
            placeholder="搜索本地资源"
            aria-label="搜索本地资源"
            onChange={(event) => setSearchDraft(event.currentTarget.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter") setSearchTerm(searchDraft.trim());
            }}
          />
          <button
            type="button"
            onClick={() => setSearchTerm(searchDraft.trim())}
            {...effectAttributes("press_feedback")}
          >
            <FolderSearch size={15} aria-hidden="true" />
            搜索
          </button>
          <button
            type="button"
            disabled={searchDraft === "" && searchTerm === ""}
            onClick={() => {
              setSearchDraft("");
              setSearchTerm("");
            }}
            {...effectAttributes("press_feedback")}
          >
            <X size={15} aria-hidden="true" />
            取消搜索
          </button>
          <span>
            {visibleResources.length} / {resources.length} 个资源包 ·{" "}
            {visibleItemCount} / {totalItemCount} 个资源项
          </span>
        </search>
        <ResourceTable
          className="resource-manager__table"
          label="本地资源索引表"
          loading={loading}
          scrollKey={page.pageKey}
          pager={<WorkListPager {...page.pager} label="本地资源索引表分页" loading={loading} />}
          columns={[
            { id: "package-select", label: "选择资源包", width: 34, min: 32, className: "resource-manager__select-column", heading: (
                <input
                  type="checkbox"
                  aria-label="选择全部可见资源包"
                  aria-checked={
                    visiblePackageSelectionMixed ? "mixed" : undefined
                  }
                  checked={allVisiblePackagesWholeSelected}
                  ref={(input) => {
                    if (input !== null) {
                      input.indeterminate = visiblePackageSelectionMixed;
                    }
                  }}
                  disabled={visibleSelectionCount === 0}
                  onChange={(event) => {
                    const checked = event.currentTarget.checked;
                    for (const resource of visibleResources) {
                      onSelectionChange(resource.entry_id, checked);
                    }
                  }}
                />
            ) },
            { id: "item-select", label: "选择资源项", width: 34, min: 32, className: "resource-manager__select-column", heading: (
                <input
                  type="checkbox"
                  aria-label="选择全部可见资源项"
                  aria-checked={visibleItemSelectionMixed ? "mixed" : undefined}
                  checked={allVisibleItemsSelected}
                  ref={(input) => {
                    if (input !== null) {
                      input.indeterminate = visibleItemSelectionMixed;
                    }
                  }}
                  disabled={visibleItemKeys.length === 0}
                  onChange={(event) => {
                    const checked = event.currentTarget.checked;
                    for (const resource of visibleResources) {
                      for (const item of resource.items) {
                        onItemSelectionChange(
                          resource.entry_id,
                          item.item_id,
                          checked,
                        );
                      }
                    }
                  }}
                />
            ) },
            ...resourceTableColumns([
              ["资源包", 156, 86], ["总大小", 70, 58], ["逻辑属", 124, 66],
              ["资源项", 156, 96], ["作者", 94, 54], ["标签", 108, 58],
              ["分类", 112, 80], ["索引状态", 132, 85], ["查看", 68, 58],
            ]),
          ]}
        >
          {visibleResources.length === 0 ? (
            <tbody>
              <tr className="resource-manager__empty">
                <td colSpan={11}>
                  {loading
                    ? "正在加载资源目录"
                    : searchTerm === ""
                      ? "暂无资源包"
                      : "没有符合搜索条件的资源包"}
                </td>
              </tr>
            </tbody>
          ) : (
            page.rows.map((resource) => {
              const displayRows = localResourceTableRowProjections(resource);
              const wholePackageSelected = wholePackageEntryIds.has(
                resource.entry_id,
              );
              const packageSelectionMixed =
                selectedEntryIds.has(resource.entry_id) &&
                !wholePackageSelected;
              return (
                <tbody
                  key={resource.entry_id}
                  className="resource-manager__package-rowgroup"
                  aria-label={`资源包 ${resource.package_name}`}
                  data-resource-entry-id={resource.entry_id}
                  data-resource-item-count={resource.items.length}
                >
                  {displayRows.map((row, itemIndex) => {
                    const item = row.item;
                    const isFirstPackageRow = itemIndex === 0;
                    const isLastPackageRow =
                      itemIndex === displayRows.length - 1;
                    const packageBoundaryClass = `${isFirstPackageRow ? " resource-manager__package-row--first" : ""}${isLastPackageRow ? " resource-manager__package-row--last" : ""}`;
                    if (item === null) {
                      return (
                        <tr
                          key={`${resource.entry_id}:empty`}
                          className={`resource-manager__package-row resource-manager__item-row resource-manager__item-row--${row.status.tone}${resource.source_issue === null ? "" : " resource-manager__package-row--issue"}${packageBoundaryClass}`}
                          title={row.status.label}
                          data-resource-level="package"
                          aria-selected={selectedEntryIds.has(
                            resource.entry_id,
                          )}
                        >
                          <td className="resource-manager__select-column resource-manager__package-only-cell">
                            <input
                              type="checkbox"
                              aria-checked={
                                packageSelectionMixed ? "mixed" : undefined
                              }
                              checked={wholePackageSelected}
                              ref={(input) => {
                                if (input !== null) {
                                  input.indeterminate = packageSelectionMixed;
                                }
                              }}
                              aria-label={`选择资源包 ${resource.package_name}`}
                              onChange={(event) =>
                                onSelectionChange(
                                  resource.entry_id,
                                  event.currentTarget.checked,
                                )
                              }
                            />
                          </td>
                          <td className="resource-manager__select-column">
                            <input
                              type="checkbox"
                              aria-label={`资源包 ${resource.package_name} 尚无可选资源项`}
                              disabled
                            />
                          </td>
                          <th
                            className="resource-manager__package-cell resource-manager__package-only-cell"
                            scope="rowgroup"
                          >
                            <ResourcePackageStructureHeading
                              resource={resource}
                              {...(onOpenStructure === undefined
                                ? {}
                                : { onOpenStructure })}
                            />
                          </th>
                          <td className="resource-manager__size-cell resource-manager__package-only-cell">
                            {formatSize(resource.total_size_bytes)}
                          </td>
                          <td className="resource-manager__containment-cell">
                            —
                          </td>
                          <td className="resource-manager__identity-cell">
                            尚未确定资源项
                          </td>
                          <td className="resource-manager__author-cell">
                            {row.responsible}
                          </td>
                          <td className="resource-manager__tags-cell">—</td>
                          <td className="resource-manager__classification-cell">
                            —
                          </td>
                          <ResourceIndexStatusCell
                            resource={resource}
                            itemId={null}
                          />
                          <td className="resource-manager__view-column">
                            <button
                              type="button"
                              title={`查看资源包 ${resource.package_name}`}
                              aria-label={`查看资源包 ${resource.package_name}`}
                              onClick={() =>
                                onView({
                                  entryId: resource.entry_id,
                                  itemId: null,
                                })
                              }
                              {...effectAttributes("press_feedback")}
                            >
                              <Eye size={16} aria-hidden="true" />
                            </button>
                          </td>
                        </tr>
                      );
                    }
                    const itemId = item.item_id;
                    const itemStatus = row.status;
                    const classificationId = row.classificationId;
                    const classificationIsLegacy =
                      classificationId !== null &&
                      !classificationOptionLabels.has(classificationId);
                    return (
                      <tr
                        key={item.item_id}
                        className={`${isFirstPackageRow ? "resource-manager__package-row " : ""}resource-manager__item-row resource-manager__item-row--${itemStatus.tone}${isFirstPackageRow && resource.source_issue !== null ? " resource-manager__package-row--issue" : ""}${packageBoundaryClass}`}
                        title={itemStatus.label}
                        aria-selected={selectedEntryIds.has(resource.entry_id)}
                        data-resource-level="item"
                        data-parent-entry-id={resource.entry_id}
                        onDoubleClick={() =>
                          void openLocalIndexedResource(resourceUse, resource.resource_id, itemId)
                        }
                      >
                        {isFirstPackageRow ? (
                          <td
                            className="resource-manager__select-column resource-manager__merged-cell"
                            rowSpan={displayRows.length}
                          >
                            <input
                              type="checkbox"
                              aria-checked={
                                packageSelectionMixed ? "mixed" : undefined
                              }
                              checked={wholePackageSelected}
                              ref={(input) => {
                                if (input !== null) {
                                  input.indeterminate = packageSelectionMixed;
                                }
                              }}
                              aria-label={`选择资源包 ${resource.package_name}`}
                              onChange={(event) =>
                                onSelectionChange(
                                  resource.entry_id,
                                  event.currentTarget.checked,
                                )
                              }
                            />
                          </td>
                        ) : null}
                        <td className="resource-manager__select-column">
                          <input
                            type="checkbox"
                            checked={selectedItemKeys.has(
                              resourceItemSelectionKey(
                                resource.entry_id,
                                item.item_id,
                              ),
                            )}
                            aria-label={`选择资源项 ${row.name}`}
                            onChange={(event) =>
                              onItemSelectionChange(
                                resource.entry_id,
                                item.item_id,
                                event.currentTarget.checked,
                              )
                            }
                          />
                        </td>
                        {isFirstPackageRow ? (
                          <th
                            className="resource-manager__package-cell resource-manager__merged-cell"
                            scope="rowgroup"
                            rowSpan={displayRows.length}
                          >
                            <ResourcePackageStructureHeading
                              resource={resource}
                              {...(onOpenStructure === undefined
                                ? {}
                                : { onOpenStructure })}
                            />
                          </th>
                        ) : null}
                        {isFirstPackageRow ? (
                          <td
                            className="resource-manager__merged-cell"
                            rowSpan={displayRows.length}
                          >
                            {formatSize(resource.total_size_bytes)}
                          </td>
                        ) : null}
                        <td className="resource-manager__containment-cell">
                          {row.containment}
                        </td>
                        <td className="resource-manager__identity-cell">
                          <strong className="resource-manager__item-heading">
                            <ResourceItemIcon
                              descriptor={row.iconDescriptor!}
                              {...(runtime === undefined ? {} : { runtime })}
                              entryId={resource.entry_id}
                              itemId={itemId}
                              size={16}
                            />
                            {row.name}
                          </strong>
                        </td>
                        <td className="resource-manager__author-cell">
                          {row.responsible}
                        </td>
                        <td className="resource-manager__tags-cell">
                          {row.tags.length === 0 ? "—" : row.tags}
                        </td>
                        <td className="resource-manager__classification-cell">
                          <select
                            className="resource-manager__cell-select"
                            value={classificationId ?? ""}
                            disabled={onClassificationChange === undefined}
                            aria-label={`资源项 ${row.name} 的分类`}
                            onChange={(event) => {
                              const next = event.currentTarget.value;
                              onClassificationChange?.(
                                resource,
                                itemId,
                                next === "" ? null : next,
                              );
                            }}
                          >
                            <option value="">待填写</option>
                            {[...classificationOptionLabels.entries()].map(
                              ([optionId, label]) => (
                                <option key={optionId} value={optionId}>
                                  {label}
                                </option>
                              ),
                            )}
                          </select>
                          {classificationIsLegacy ? (
                            <small className="resource-manager__classification-advisory">
                              分类不是最新版
                            </small>
                          ) : null}
                        </td>
                        <ResourceIndexStatusCell
                          resource={resource}
                          itemId={itemId}
                        />
                        <td className="resource-manager__view-column">
                          <button
                            type="button"
                            title={`查看资源项 ${row.name}`}
                            aria-label={`查看资源项 ${row.name}`}
                            onClick={() =>
                              onView({ entryId: resource.entry_id, itemId })
                            }
                            {...effectAttributes("press_feedback")}
                          >
                            <Eye size={16} aria-hidden="true" />
                          </button>
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              );
            })
          )}
        </ResourceTable>
      </div>
    );
  },
);

function normalizeStage1StructurePath(value: string): string {
  return value.replaceAll("\\", "/").replace(/^\/+|\/+$/gu, "");
}

export function normalizeStage1StructureSelection(
  paths: readonly string[],
): string[] {
  const normalized = [
    ...new Set(paths.map(normalizeStage1StructurePath).filter(Boolean)),
  ]
    .filter((path) => path !== ".")
    .sort();
  const selected: string[] = [];
  for (const path of normalized) {
    if (
      selected.some((candidate) =>
        stage1StructurePathsConflict(candidate, path),
      )
    ) {
      continue;
    }
    selected.push(path);
  }
  return selected;
}

export function resourceManagerStage1StructureInitialSelection(
  formalPaths: readonly string[],
  suggestedPaths: readonly string[],
  nodes: readonly Pick<
    ResourceManagerStage1StructureNode,
    "relative_path" | "selectable"
  >[],
): string[] {
  const formalSelection = normalizeStage1StructureSelection(formalPaths);
  if (formalSelection.length > 0) return formalSelection;
  const selectablePaths = new Set(
    nodes.filter((node) => node.selectable).map((node) => node.relative_path),
  );
  return normalizeStage1StructureSelection(suggestedPaths).filter((path) =>
    selectablePaths.has(path),
  );
}

export function resourceManagerStage1StructureSaveFailureLabel(
  failure: unknown,
): string {
  const code =
    failure instanceof DesktopRuntimeError ? `（错误码：${failure.code}）` : "";
  return `资源结构保存失败${code}；窗口已保留，未将本次修改显示为成功`;
}

export function resourceManagerStage1StructureSavedNotice(
  result: Pick<
    ResourceManagerStage1StructureReplaceResult,
    "resource_item_count" | "added_item_ids" | "removed_item_ids"
  >,
): string {
  if (
    result.resource_item_count === 0 &&
    result.added_item_ids.length === 0 &&
    result.removed_item_ids.length === 0
  ) {
    return "资源结构未变化：当前没有资源项";
  }
  const count = result.resource_item_count;
  const summary = `资源结构已保存：${count} 个正式资源项，新增 ${result.added_item_ids.length} 项，删除 ${result.removed_item_ids.length} 项`;
  return count === 0 ? `${summary}；结构判断未完成` : summary;
}

export function stage1StructureSelectionsEqual(
  left: readonly string[],
  right: readonly string[],
): boolean {
  const normalizedLeft = normalizeStage1StructureSelection(left);
  const normalizedRight = normalizeStage1StructureSelection(right);
  return (
    normalizedLeft.length === normalizedRight.length &&
    normalizedLeft.every((path, index) => path === normalizedRight[index])
  );
}

export function stage1StructurePathsConflict(
  left: string,
  right: string,
): boolean {
  const normalizedLeft = normalizeStage1StructurePath(left);
  const normalizedRight = normalizeStage1StructurePath(right);
  return (
    normalizedLeft === "." ||
    normalizedRight === "." ||
    normalizedLeft === normalizedRight ||
    normalizedLeft.startsWith(`${normalizedRight}/`) ||
    normalizedRight.startsWith(`${normalizedLeft}/`)
  );
}

export function stage1StructureSelectionAfterToggle(
  current: ReadonlySet<string>,
  relativePath: string,
  checked: boolean,
): Set<string> {
  const normalized = normalizeStage1StructurePath(relativePath);
  const next = new Set(normalizeStage1StructureSelection([...current]));
  if (normalized === "" || normalized === ".") return next;
  if (!checked) {
    next.delete(normalized);
    return next;
  }
  for (const selectedPath of next) {
    if (stage1StructurePathsConflict(selectedPath, normalized)) {
      next.delete(selectedPath);
    }
  }
  next.add(normalized);
  return next;
}

export function stage1StructureReplacementAcknowledgementIsConsistent(
  result: ResourceManagerStage1StructureReplaceResult,
  expectedEntry: string | readonly string[],
): boolean {
  // Older callers passed the request's selections. Those are not a proof of
  // what was saved; only bind the reply to the target and its committed catalog.
  if (typeof expectedEntry === "string" && result.entry_id !== expectedEntry) {
    return false;
  }
  const resource = result.catalog.resources.find(
    (candidate) => candidate.entry_id === result.entry_id,
  );
  return (
    resource !== undefined &&
    !result.selected_paths.includes(".") &&
    result.resource_item_count === resource.items.length &&
    resource.item_count === resource.items.length
  );
}

const STAGE1_STRUCTURE_ROW_HEIGHT = 35;
const STAGE1_STRUCTURE_WINDOW_ROWS = 40;
const STAGE1_STRUCTURE_WINDOW_OVERSCAN = 8;

export type Stage1StructureWindowRow = Readonly<{
  index: number;
  node: ResourceManagerStage1StructureNode;
}>;

export function stage1StructureWindow(
  nodes: readonly ResourceManagerStage1StructureNode[],
  scrollTop: number,
): readonly Stage1StructureWindowRow[] {
  const firstVisibleIndex = Math.floor(
    Math.max(0, scrollTop) / STAGE1_STRUCTURE_ROW_HEIGHT,
  );
  const startIndex = Math.max(
    0,
    firstVisibleIndex - STAGE1_STRUCTURE_WINDOW_OVERSCAN,
  );
  const endIndex = Math.min(
    nodes.length,
    startIndex + STAGE1_STRUCTURE_WINDOW_ROWS,
  );
  return nodes.slice(startIndex, endIndex).map((node, offset) => ({
    index: startIndex + offset,
    node,
  }));
}

export function ResourceStage1StructureDialog({
  entryId,
  runtime,
  continuation = null,
  suggestedPaths,
  readOnly = false,
  onClose,
  onSaved,
}: Readonly<{
  entryId: string;
  runtime: ResourceManagerRuntimePort;
  continuation?: ResourceManagerStage1StructureContinuation | null;
  suggestedPaths?: readonly string[];
  readOnly?: boolean;
  onClose: () => void;
  onSaved: (result: ResourceManagerStage1StructureReplaceResult) => void;
}>) {
  const [structure, setStructure] =
    useState<ResourceManagerStage1StructureLoadResult | null>(null);
  const [selectedPaths, setSelectedPaths] = useState<Set<string>>(new Set());
  const [iconChanges, setIconChanges] = useState<
    Map<string, ResourceManagerItemIconChange>
  >(new Map());
  const iconChangesRef = useRef(iconChanges);
  iconChangesRef.current = iconChanges;
  const iconPickerSequence = useRef(0);
  const [iconPickerBusyPath, setIconPickerBusyPath] = useState<string | null>(
    null,
  );
  const [structureScrollTop, setStructureScrollTop] = useState(0);
  const [confirmSave, setConfirmSave] = useState(false);
  const [busy, setBusy] = useState<"load" | "save" | null>("load");
  const [error, setError] = useState<string | null>(null);

  const releaseIconChangeReferences = useCallback(
    (changes: ReadonlyMap<string, ResourceManagerItemIconChange>): void => {
      const refs = [...changes.values()]
        .filter(
          (
            change,
          ): change is Extract<
            ResourceManagerItemIconChange,
            { kind: "picker_item_ref" }
          > => change.kind === "picker_item_ref",
        )
        .map((change) => change.item_ref);
      if (refs.length > 0)
        void releaseSystemFileReferences(refs).catch(() => undefined);
    },
    [],
  );

  function setIconChange(
    relativePath: string,
    change: ResourceManagerItemIconChange | null,
  ): void {
    const previous = iconChangesRef.current.get(relativePath);
    const next = new Map(iconChangesRef.current);
    if (change === null) next.delete(relativePath);
    else next.set(relativePath, change);
    iconChangesRef.current = next;
    setIconChanges(next);
    if (
      previous?.kind === "picker_item_ref" &&
      (change?.kind !== "picker_item_ref" ||
        change.item_ref !== previous.item_ref)
    ) {
      void releaseSystemFileReferences([previous.item_ref]).catch(
        () => undefined,
      );
    }
  }

  const clearIconChanges = useCallback((): void => {
    releaseIconChangeReferences(iconChangesRef.current);
    const next = new Map<string, ResourceManagerItemIconChange>();
    iconChangesRef.current = next;
    setIconChanges(next);
  }, [releaseIconChangeReferences]);

  useEffect(
    () => () => releaseIconChangeReferences(iconChangesRef.current),
    [releaseIconChangeReferences],
  );

  useEffect(() => {
    let active = true;
    setBusy("load");
    setStructure(null);
    setError(null);
    void runtime
      .loadStage1Structure({ entry_id: entryId })
      .then((result) => {
        if (!active) return;
        if (result.entry_id !== entryId) {
          throw new Error("Stage 1 structure load acknowledgement mismatch");
        }
        clearIconChanges();
        setStructure(result);
        setSelectedPaths(
          new Set(
            resourceManagerStage1StructureInitialSelection(
              result.selected_paths,
              suggestedPaths ?? [],
              result.nodes,
            ),
          ),
        );
        setStructureScrollTop(0);
      })
      .catch((cause: unknown) => {
        if (active) setError(runtimeErrorText(cause, "完整资源目录读取失败"));
      })
      .finally(() => {
        if (active) setBusy(null);
      });
    return () => {
      active = false;
    };
  }, [clearIconChanges, entryId, runtime, suggestedPaths]);

  async function chooseIcon(relativePath: string): Promise<void> {
    if (busy !== null || iconPickerBusyPath !== null) return;
    const sequence = iconPickerSequence.current + 1;
    iconPickerSequence.current = sequence;
    setIconPickerBusyPath(relativePath);
    try {
      const selection = await selectSystemFiles({
        request_id: `resource-manager-item-icon-${sequence}`,
        purpose: "resource.manager_item_icon",
        mode: "files",
        multiple: false,
        recursive: false,
        title: "选择资源项图标",
        filters: [
          {
            name: "图片",
            extensions: ["gif", "jpeg", "jpg", "png", "webp"],
          },
        ],
      });
      if (selection.status === "cancelled") return;
      const item = selection.items[0];
      if (item === undefined || item.kind !== "file") {
        throw new Error("resource.manager_item_icon_selection_invalid");
      }
      setIconChange(relativePath, {
        kind: "picker_item_ref",
        item_ref: item.item_ref,
      });
    } catch (cause) {
      if (iconPickerSequence.current === sequence) {
        setError(runtimeErrorText(cause, "资源项图标选择失败"));
      }
    } finally {
      if (iconPickerSequence.current === sequence) setIconPickerBusyPath(null);
    }
  }

  async function save(): Promise<void> {
    if (busy !== null || readOnly || structure?.entry_id !== entryId) return;
    setBusy("save");
    setError(null);
    const requestedPaths = normalizeStage1StructureSelection([
      ...selectedPaths,
    ]);
    if (continuation !== null && requestedPaths.length === 0) {
      setError("当前结构确认至少需要勾选一个正式资源项");
      setBusy(null);
      return;
    }
    let result: ResourceManagerStage1StructureReplaceResult;
    try {
      const icon_changes_by_relative_path: Record<
        string,
        ResourceManagerItemIconChange
      > = Object.fromEntries(
        [...iconChangesRef.current].filter(([path]) => selectedPaths.has(path)),
      );
      result = await runtime.replaceStage1Structure({
        entry_id: entryId,
        selected_paths: requestedPaths,
        icon_changes_by_relative_path,
        ...(continuation === null ? {} : { continuation }),
      });
      if (!stage1StructureReplacementAcknowledgementIsConsistent(result, entryId)) {
        throw new Error(
          "Stage 1 structure replacement acknowledgement mismatch",
        );
      }
    } catch (failure) {
      setError(resourceManagerStage1StructureSaveFailureLabel(failure));
      setBusy(null);
      return;
    }
    clearIconChanges();
    onSaved(result);
    onClose();
    setBusy(null);
  }

  const originalSelectedPaths = new Set(
    normalizeStage1StructureSelection(structure?.selected_paths ?? []),
  );
  const removedPathCount = [...originalSelectedPaths].filter(
    (path) => !selectedPaths.has(path),
  ).length;
  const addedPathCount = [...selectedPaths].filter(
    (path) => !originalSelectedPaths.has(path),
  ).length;
  const structureRows = stage1StructureWindow(
    structure?.nodes ?? [],
    structureScrollTop,
  );

  return (
    <div className="resource-manager__modal-layer">
      <section
        className="resource-manager__structure-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="resource-stage1-structure-title"
      >
        <header>
          <div>
            <FolderTree size={18} aria-hidden="true" />
            <div>
              <h2 id="resource-stage1-structure-title">资源结构</h2>
              <span>{structure?.package_name ?? "正在读取完整目录"}</span>
            </div>
          </div>
          <button
            type="button"
            title="关闭"
            aria-label="关闭资源结构"
            disabled={busy === "save"}
            onClick={onClose}
            {...effectAttributes("press_feedback")}
          >
            <X size={17} aria-hidden="true" />
          </button>
        </header>
        {readOnly ? (
          <p className="resource-manager__workflow-status">
            历史结构审核记录只读；可在资源表单独修改正式结构。
          </p>
        ) : null}
        <div
          className="resource-manager__structure-tree"
          onScroll={(event) =>
            setStructureScrollTop(event.currentTarget.scrollTop)
          }
        >
          {error === null ? null : <p role="alert">{error}</p>}
          {busy === "load" ? (
            <p role="status">正在读取完整目录</p>
          ) : structure === null ? null : (
            <ul
              aria-label="完整资源目录"
              style={{
                height: structure.nodes.length * STAGE1_STRUCTURE_ROW_HEIGHT,
              }}
            >
              {structureRows.map(({ index, node }) => {
                const relativePath = normalizeStage1StructurePath(
                  node.relative_path,
                );
                const selectable = node.selectable && relativePath !== ".";
                const checked = selectedPaths.has(relativePath);
                const depth =
                  relativePath === "."
                    ? 0
                    : relativePath.split("/").filter(Boolean).length - 1;
                const iconDescriptor = resourceItemIconDescriptor(node);
                const pendingIconChange = iconChanges.get(relativePath);
                const iconCanClear =
                  pendingIconChange?.kind === "picker_item_ref" ||
                  (pendingIconChange?.kind !== "clear" &&
                    iconDescriptor.has_custom_icon);
                return (
                  <li
                    key={relativePath}
                    style={{
                      height: STAGE1_STRUCTURE_ROW_HEIGHT,
                      paddingInlineStart: depth * 20,
                      top: index * STAGE1_STRUCTURE_ROW_HEIGHT,
                    }}
                  >
                    <label>
                      <input
                        type="checkbox"
                        checked={checked}
                        disabled={busy !== null || readOnly || !selectable}
                        onChange={(event) => {
                          const nextChecked = event.currentTarget.checked;
                          if (!nextChecked) setIconChange(relativePath, null);
                          setSelectedPaths((current) =>
                            stage1StructureSelectionAfterToggle(
                              current,
                              relativePath,
                              nextChecked,
                            ),
                          );
                        }}
                      />
                      <ResourceItemIcon
                        descriptor={iconDescriptor}
                        runtime={runtime}
                        entryId={entryId}
                        itemId={node.item_id}
                        size={16}
                      />
                      <span>{node.display_name}</span>
                      {node.size_bytes === null ? null : (
                        <small>{formatSize(node.size_bytes)}</small>
                      )}
                      {!readOnly && selectable && checked ? (
                        <span className="resource-manager__structure-icon-actions">
                          <button
                            type="button"
                            title="更换资源项图标"
                            aria-label={`更换 ${node.display_name} 的资源项图标`}
                            disabled={
                              busy !== null || iconPickerBusyPath !== null
                            }
                            onClick={(event) => {
                              event.preventDefault();
                              event.stopPropagation();
                              void chooseIcon(relativePath);
                            }}
                            {...effectAttributes("press_feedback")}
                          >
                            <ImagePlus size={13} aria-hidden="true" />
                          </button>
                          <button
                            type="button"
                            title="清除资源项图标"
                            aria-label={`清除 ${node.display_name} 的资源项图标`}
                            disabled={
                              busy !== null ||
                              iconPickerBusyPath !== null ||
                              !iconCanClear
                            }
                            onClick={(event) => {
                              event.preventDefault();
                              event.stopPropagation();
                              setIconChange(relativePath, { kind: "clear" });
                            }}
                            {...effectAttributes("press_feedback")}
                          >
                            <Eraser size={13} aria-hidden="true" />
                          </button>
                        </span>
                      ) : null}
                    </label>
                  </li>
                );
              })}
            </ul>
          )}
        </div>
        <footer>
          <span>{selectedPaths.size} 个资源项</span>
          <button
            type="button"
            disabled={busy !== null}
            onClick={onClose}
            {...effectAttributes("press_feedback")}
          >
            取消
          </button>
          <button
            type="button"
            disabled={busy !== null || readOnly || structure?.entry_id !== entryId}
            title={readOnly ? "历史结构审核记录只读" : "保存当前完整结构"}
            onClick={() => setConfirmSave(true)}
            {...effectAttributes("press_feedback")}
          >
            {busy === "save" ? (
              <LoaderCircle
                className="resource-manager__spinner"
                size={15}
                aria-hidden="true"
              />
            ) : (
              <Save size={15} aria-hidden="true" />
            )}
            确定
          </button>
        </footer>
      </section>
        {!readOnly && confirmSave ? (
        <div className="resource-manager__modal-layer resource-manager__modal-layer--nested">
          <section
            className="resource-index-review__reject-dialog"
            role="alertdialog"
            aria-modal="true"
            aria-labelledby="resource-structure-confirm-title"
          >
            <header>
              <div>
                <FolderTree size={18} aria-hidden="true" />
                <strong id="resource-structure-confirm-title">
                  确认资源结构
                </strong>
              </div>
            </header>
            <p>
              将以当前 {selectedPaths.size} 个勾选项替换资源结构。新增{" "}
              {addedPathCount}
              项将成为未索引资源项；取消 {removedPathCount}
              项会删除这些资源项的本地索引信息。
            </p>
            <footer>
              <button
                type="button"
                disabled={busy !== null}
                onClick={() => setConfirmSave(false)}
                {...effectAttributes("press_feedback")}
              >
                取消
              </button>
              <button
                type="button"
                disabled={busy !== null}
                onClick={() => {
                  setConfirmSave(false);
                  void save();
                }}
                {...effectAttributes("press_feedback")}
              >
                确认保存
              </button>
            </footer>
          </section>
        </div>
      ) : null}
    </div>
  );
}

function resourceIndexReviewFactResource(
  unit: ResourceIndexReviewFactUnitView,
  catalogResource: ResourceManagerResourceInfo | undefined,
): ResourceManagerResourceInfo {
  const fallback = {
    entry_id: unit.entry_id,
    resource_id: 0,
    record_revision: 0,
    package_name: unit.package_name,
    absolute_folder_path: "",
    credential_absolute_path: "",
    credential_file_name: "",
    credential_revision: unit.fact_snapshot.credential_revision,
    credential_updated_at_unix_ms: unit.completed_at_unix_ms,
    credential_modified_at_unix_ms: null,
    credential_size_bytes: null,
    status: 2,
    source_issue: null,
    index_execution: {
      attempt_count: 0,
      max_attempts: 3,
      next_retry_at_unix_ms: null,
      last_feedback_code: null,
    },
    total_size_bytes: null,
    is_latest: null,
    category: null,
    keywords: [],
    item_count: unit.items.length,
    item_summary: [],
    script_facts: {
      boundary_kind: "directory_root",
      primary_entry_ref: ".",
      folder_modified_at_unix_ms: null,
      indexed_folder_modified_at_unix_ms: null,
      total_size_bytes: null,
      observed_at_unix_ms: unit.completed_at_unix_ms,
      extractor_id: "resource.review_queue",
      extractor_version: "1",
      completeness: "complete",
    },
    llm_semantics: {
      category: null,
      keywords: [],
      short_summary: null,
      long_summary: null,
      tags: [],
      aliases: [],
      creators: [],
      series: null,
      languages: [],
      external_references: [],
      external_evaluations: [],
      custom_fields: {},
      provenance: null,
    },
    items: [],
    artifact_refs: [],
    orphaned_artifacts: [],
    index_document_revision: null,
    index_stage: {
      execution_mode: "automatic",
      fact_snapshot: null,
      boundary_review: [],
      review_units: [],
      receipts: { facts: null, classifications: [], knowledge: [] },
    },
    indexed_at_unix_ms: null,
    update_detected: null,
  } as unknown as ResourceManagerResourceInfo;
  const base = catalogResource ?? fallback;
  return {
    ...base,
    package_name: unit.package_name,
    credential_revision: unit.fact_snapshot.credential_revision,
    item_count: unit.items.length,
    items: [...unit.items],
    index_document_revision: null,
    index_stage: {
      ...base.index_stage,
      execution_mode: "automatic",
      fact_snapshot: unit.fact_snapshot,
      boundary_review: [],
      review_units: [unit.review_unit],
    },
  };
}

function resourceIndexReviewFactUnitRequiresInput(
  unit: ResourceIndexReviewFactUnitView,
  draft: ResourceReviewDraft,
): boolean {
  const resource = resourceIndexReviewFactResource(unit, undefined);
  const packageRequiresInput =
    resourceIndexReviewFactUnitHasPackageFacts(unit) &&
    resourceManagerReviewRowRequiresInputWithDraft(
      resource,
      null,
      draft.get(resourceReviewDraftKey(unit.entry_id, null, unit.unit_id)),
    );
  return (
    packageRequiresInput ||
    unit.review_unit.item_ids.some((itemId) =>
      resourceManagerReviewRowRequiresInputWithDraft(
        resource,
        itemId,
        draft.get(resourceReviewDraftKey(unit.entry_id, itemId, unit.unit_id)),
      ),
    )
  );
}

export function resourceIndexReviewFactUnitHasPackageFacts(
  unit: ResourceIndexReviewFactUnitView,
): boolean {
  return [
    ...unit.fact_snapshot.required_facts,
    ...unit.fact_snapshot.generated_values,
    ...unit.fact_snapshot.human_overrides,
  ].some((fact) => fact.item_id === null);
}

export function resourceIndexReviewDraftFromUnits(
  units: readonly ResourceIndexReviewUnitView[],
): Map<string, ResourceReviewDraftItem> {
  const hydrated = new Map<string, ResourceReviewDraftItem>();
  for (const unit of units) {
    if (unit.kind !== "fact" || unit.review_draft == null) continue;
    const stored = unit.review_draft;
    const updateItem = (
      itemId: string | null,
      update: (current: ResourceReviewDraftItem) => ResourceReviewDraftItem,
    ) => {
      const key = resourceReviewDraftKey(unit.entry_id, itemId, unit.unit_id);
      const current =
        hydrated.get(key) ??
        ({
          unitId: unit.unit_id,
          entryId: unit.entry_id,
          itemId,
          fieldDrafts: {},
          classificationTouched: false,
          classificationId: null,
          indexingNoteTouched: false,
          indexingNote: "",
        } satisfies ResourceReviewDraftItem);
      hydrated.set(key, update(current));
    };

    for (const field of stored.decision.field_overrides) {
      const replacement = field.replacement;
      updateItem(field.item_id, (current) => ({
        ...current,
        fieldDrafts: {
          ...current.fieldDrafts,
          [field.field_id]:
            replacement?.status === "not_available"
              ? { status: "not_available", value: "" }
              : {
                  status: "known",
                  value:
                    replacement?.status === "known"
                      ? factDraftValue(replacement)
                      : "",
                },
        },
      }));
    }
    for (const field of stored.cleared_field_keys) {
      updateItem(field.item_id, (current) => ({
        ...current,
        fieldDrafts: {
          ...current.fieldDrafts,
          [field.field_id]: { status: "known", value: "" },
        },
      }));
    }
    for (const classification of stored.decision.classification_overrides) {
      updateItem(classification.item_id, (current) => ({
        ...current,
        classificationTouched: true,
        classificationId:
          classification.replacement?.status === "known"
            ? classification.replacement.classification_id
            : null,
      }));
    }
    for (const itemId of stored.cleared_classification_item_ids) {
      updateItem(itemId, (current) => ({
        ...current,
        classificationTouched: true,
        classificationId: null,
      }));
    }
    for (const instruction of stored.decision.item_instruction_updates) {
      updateItem(instruction.item_id, (current) => ({
        ...current,
        indexingNoteTouched: true,
        indexingNote: instruction.indexing_note,
      }));
    }
  }
  return hydrated;
}

function sortResourceIndexReviewSaveDecisions(
  decisions: ResourceIndexReviewUnitSaveDecision[],
): ResourceIndexReviewUnitSaveDecision[] {
  return decisions.sort((left, right) => {
    const leftKey = `${left.entry_id}\0${left.unit_id}`;
    const rightKey = `${right.entry_id}\0${right.unit_id}`;
    return leftKey < rightKey ? -1 : leftKey > rightKey ? 1 : 0;
  });
}

export function resourceIndexReviewDraftSaveDecisions(
  units: readonly ResourceIndexReviewUnitView[],
  draft: ResourceReviewDraft,
): ResourceIndexReviewUnitSaveDecision[] {
  const decisions: ResourceIndexReviewUnitSaveDecision[] = [];
  for (const unit of units) {
    if (unit.kind === "boundary") {
      continue;
    }
    const unitDrafts = [...draft.values()].filter(
      (item) =>
        item.entryId === unit.entry_id &&
        item.unitId === unit.unit_id &&
        (item.itemId === null ||
          unit.review_unit.item_ids.includes(item.itemId)),
    );
    const persistedAcknowledgements =
      unit.review_draft?.review_acknowledgements;
    const confirmedStandaloneItemIds = new Set(
      persistedAcknowledgements?.confirmed_standalone_item_ids ?? [],
    );
    let packageFactsConfirmed =
      persistedAcknowledgements?.package_facts_confirmed ?? false;
    const resource = resourceIndexReviewFactResource(unit, undefined);
    if (unit.review_unit.containing_group === null) {
      for (const itemId of unit.review_unit.item_ids) {
        if (
          !resourceManagerReviewRowRequiresInputWithDraft(
            resource,
            itemId,
            draft.get(
              resourceReviewDraftKey(unit.entry_id, itemId, unit.unit_id),
            ),
          )
        ) {
          confirmedStandaloneItemIds.add(itemId);
        }
      }
    }
    if (
      resourceIndexReviewFactUnitHasPackageFacts(unit) &&
      !resourceManagerReviewRowRequiresInputWithDraft(
        resource,
        null,
        draft.get(resourceReviewDraftKey(unit.entry_id, null, unit.unit_id)),
      )
    ) {
      packageFactsConfirmed = true;
    }
    const reviewAcknowledgements =
      confirmedStandaloneItemIds.size > 0 || packageFactsConfirmed
        ? {
            confirmed_standalone_item_ids: [
              ...confirmedStandaloneItemIds,
            ].sort(),
            package_facts_confirmed: packageFactsConfirmed,
          }
        : null;
    if (
      unitDrafts.length === 0 &&
      unit.review_draft == null &&
      reviewAcknowledgements === null
    ) {
      continue;
    }

    const fieldOverrides: ResourceIndexFactOverridePatch[] = [];
    const classificationOverrides: ResourceIndexClassificationOverridePatch[] =
      [];
    const itemInstructionUpdates: ResourceIndexItemInstructionPatchView[] = [];
    for (const itemDraft of unitDrafts) {
      for (const [fieldId, fieldDraft] of Object.entries(
        itemDraft.fieldDrafts,
      )) {
        const replacement =
          fieldDraft.status === "not_available"
            ? factNotAvailableReplacement(fieldId)
            : fieldDraft.value.trim() === ""
              ? null
              : factReplacementFromDraft(
                  fieldId,
                  fieldDraft.value,
                  resourceIndexReviewUnitFieldCardinality(unit, fieldId),
                );
        fieldOverrides.push({
          item_id: itemDraft.itemId,
          field_id: fieldId,
          replacement,
          provenance: humanFactProvenance(),
        });
      }
      if (
        itemDraft.itemId !== null &&
        itemDraft.classificationTouched === true
      ) {
        const provenance = humanFactProvenance();
        classificationOverrides.push({
          item_id: itemDraft.itemId,
          replacement:
            itemDraft.classificationId === null
              ? null
              : {
                  status: "known",
                  classification_id: itemDraft.classificationId,
                  confidence_basis_points: 10_000,
                  rationale: "Confirmed by the user",
                  provenance,
                },
          provenance,
        });
      }
      if (itemDraft.itemId !== null && itemDraft.indexingNoteTouched === true) {
        itemInstructionUpdates.push({
          item_id: itemDraft.itemId,
          indexing_note: itemDraft.indexingNote ?? "",
        });
      }
    }
    fieldOverrides.sort((left, right) => {
      const leftKey = `${left.item_id ?? ""}\0${left.field_id}`;
      const rightKey = `${right.item_id ?? ""}\0${right.field_id}`;
      return leftKey < rightKey ? -1 : leftKey > rightKey ? 1 : 0;
    });
    classificationOverrides.sort((left, right) =>
      left.item_id < right.item_id ? -1 : left.item_id > right.item_id ? 1 : 0,
    );
    itemInstructionUpdates.sort((left, right) =>
      left.item_id < right.item_id ? -1 : left.item_id > right.item_id ? 1 : 0,
    );
    decisions.push({
      entry_id: unit.entry_id,
      unit_id: unit.unit_id,
      payload_sha256: unit.payload_sha256,
      decision: {
        kind: "fact",
        payload: {
          structure_action: null,
          field_overrides: fieldOverrides,
          classification_overrides: classificationOverrides,
          item_instruction_updates: itemInstructionUpdates,
          review_acknowledgements: reviewAcknowledgements,
        },
      },
    });
  }
  return sortResourceIndexReviewSaveDecisions(decisions);
}

export function resourceIndexReviewRefillRequest(
  units: readonly ResourceIndexReviewUnitView[],
): ResourceIndexReviewRefillRequest {
  return {
    units: units.flatMap((unit) =>
      unit.kind === "fact"
        ? [
            {
              entry_id: unit.entry_id,
              unit_id: unit.unit_id,
              payload_sha256: unit.payload_sha256,
            },
          ]
        : [],
    ),
  };
}

export function resourceIndexReviewRefillCompletionNotice(
  completed: ResourceIndexReviewRefillResult,
): string {
  const summary = completed.summary;
  return [
    `AI 已尝试 ${summary.attempted_unit_count}/${summary.requested_unit_count} 个事实审核单元`,
    `自动改善 ${summary.resolved_target_count} 个条目`,
    `仍有 ${summary.unresolved_target_count} 个条目需人工处理`,
    `失败 ${summary.failed_unit_count} 个`,
    `取消 ${summary.cancelled_unit_count} 个`,
    "结果仍需人工保存确认",
  ].join("；");
}

export function resourceIndexReviewRefillDisabledReason({
  hasEligibleLegacyFactUnit,
  hasDirectReview,
}: Readonly<{
  hasEligibleLegacyFactUnit: boolean;
  hasDirectReview: boolean;
}>): string | null {
  if (hasEligibleLegacyFactUnit) return null;
  return hasDirectReview
    ? "当前直写审核暂不支持 AI 重新填写"
    : "当前没有可由 AI 重新填写的事实审核单元";
}

type ResourceIndexReviewUnitIdentity = Readonly<{
  entry_id: string;
  unit_id: string;
}>;

function resourceIndexReviewUnitIdentityKey(
  unit: ResourceIndexReviewUnitIdentity,
): string {
  return `${unit.entry_id}\0${unit.unit_id}`;
}

export function resourceIndexReviewReadbackSummary(
  submittedUnits: readonly ResourceIndexReviewUnitIdentity[],
  review: ResourceIndexReviewLoadResult,
): Readonly<{
  submittedUnitCount: number;
  appliedUnitCount: number;
  pendingUnitCount: number;
  pendingPackageUnitCount: number;
  pendingItemUnitCount: number;
}> {
  const submitted = new Set(
    submittedUnits.map(resourceIndexReviewUnitIdentityKey),
  );
  const pending = new Set(review.units.map(resourceIndexReviewUnitIdentityKey));
  const pendingKinds = new Map<string, "package" | "item">();
  for (const projection of review.stage1_direct_reviews ?? []) {
    for (const unit of projection.units) {
      if (unit.review_binding !== null && unit.review_binding !== undefined) {
        const key = resourceIndexReviewUnitIdentityKey(unit.review_binding);
        pending.add(key);
        pendingKinds.set(key, unit.fact.target.target_kind);
      }
    }
  }
  for (const projection of review.stage1_direct_structure_reviews ?? []) {
    pending.add(resourceIndexReviewUnitIdentityKey(projection.review_binding));
  }
  let pendingUnitCount = 0;
  let pendingPackageUnitCount = 0;
  let pendingItemUnitCount = 0;
  for (const key of submitted) {
    if (!pending.has(key)) continue;
    pendingUnitCount += 1;
    if (pendingKinds.get(key) === "package") pendingPackageUnitCount += 1;
    if (pendingKinds.get(key) === "item") pendingItemUnitCount += 1;
  }
  return {
    submittedUnitCount: submitted.size,
    appliedUnitCount: submitted.size - pendingUnitCount,
    pendingUnitCount,
    pendingPackageUnitCount,
    pendingItemUnitCount,
  };
}

export function resourceIndexReviewPublishReadbackPresentation(
  summary: ReturnType<typeof resourceIndexReviewReadbackSummary>,
  outcomes: Readonly<{
    publishedCount: number;
    transitionedCount: number;
    discardedCount: number;
  }>,
): Readonly<{ notice: string | null; error: string | null }> {
  const noticeParts: string[] = [];
  if (summary.appliedUnitCount > 0) {
    noticeParts.push(`回读确认 ${summary.appliedUnitCount} 个审核单元已经生效`);
  }
  if (summary.pendingUnitCount === 0 && summary.submittedUnitCount > 0) {
    if (outcomes.publishedCount > 0) {
      noticeParts.push("审查队列已完成发布");
    }
    if (outcomes.discardedCount > 0) {
      noticeParts.push(`${outcomes.discardedCount} 个单元已按决定丢弃`);
    }
    if (outcomes.publishedCount === 0 && outcomes.discardedCount === 0) {
      noticeParts.push("提交单元已从待审队列移除");
    }
  } else if (outcomes.transitionedCount > 0) {
    noticeParts.push(
      `${outcomes.transitionedCount} 个结构单元已重建并返回待填写`,
    );
  }
  return {
    notice: noticeParts.length === 0 ? null : noticeParts.join("；"),
    error:
      summary.pendingUnitCount === 0
        ? null
        : summary.pendingPackageUnitCount === summary.pendingUnitCount &&
            summary.pendingPackageUnitCount > 0
          ? `子项审核已完成，尚需确认 ${summary.pendingPackageUnitCount} 个资源包汇总；此次保存未完成包级确认`
          : `此次保存后仍有 ${summary.pendingUnitCount} 个审核单元待确认（第一阶段直写资源包 ${summary.pendingPackageUnitCount} 个，资源项 ${summary.pendingItemUnitCount} 个）；请处理带警告图标和“需要人工确认”文字的字段`,
  };
}

export function resourceIndexReviewFailureReadbackPresentation(
  summary: ReturnType<typeof resourceIndexReviewReadbackSummary>,
  options: Readonly<{ reviewConflict: boolean; diagnostic: string }>,
): Readonly<{ notice: string | null; error: string | null }> {
  const neutralReadbackNotice =
    summary.appliedUnitCount === 0
      ? null
      : `回读仅确认 ${summary.appliedUnitCount} 个提交单元已离开待审队列，未核验具体决定`;
  if (options.reviewConflict) {
    return {
      notice: neutralReadbackNotice,
      error:
        summary.pendingUnitCount === 0
          ? `审核内容已变化${options.diagnostic}；提交单元已离开待审队列，无法确认本次决定生效`
          : `审核内容已变化${options.diagnostic}；已按服务端最新审查表重建草稿，仍有 ${summary.pendingUnitCount} 个提交单元待审`,
    };
  }
  return {
    notice: neutralReadbackNotice,
    error:
      summary.submittedUnitCount > 0 && summary.pendingUnitCount === 0
        ? `审核结果提交失败${options.diagnostic}；提交单元已离开可编辑待审队列，但未核验发布结果，请不要将本次操作视为成功`
        : `审核结果提交失败${options.diagnostic}；已按服务端审查表重建草稿，仍有 ${summary.pendingUnitCount} 个提交单元待审`,
  };
}

export function resourceIndexReviewSaveDecisions(
  units: readonly ResourceIndexReviewUnitView[],
  draft: ResourceReviewDraft,
): ResourceIndexReviewUnitSaveDecision[] {
  const decisions: ResourceIndexReviewUnitSaveDecision[] = [];
  for (const unit of units) {
    if (unit.kind === "boundary") {
      continue;
    }
    if (resourceIndexReviewFactUnitRequiresInput(unit, draft)) continue;

    const fieldOverrides: ResourceIndexFactOverridePatch[] = [];
    const classificationOverrides: ResourceIndexClassificationOverridePatch[] =
      [];
    const itemInstructionUpdates: ResourceIndexItemInstructionPatchView[] = [];
    const reviewedItemIds: Array<string | null> = [
      ...(resourceIndexReviewFactUnitHasPackageFacts(unit) ? [null] : []),
      ...unit.review_unit.item_ids,
    ];
    for (const itemId of reviewedItemIds) {
      const itemDraft = draft.get(
        resourceReviewDraftKey(unit.entry_id, itemId, unit.unit_id),
      );
      for (const [fieldId, fieldDraft] of Object.entries(
        itemDraft?.fieldDrafts ?? {},
      )) {
        const replacement =
          fieldDraft.status === "not_available"
            ? factNotAvailableReplacement(fieldId)
            : factReplacementFromDraft(
                fieldId,
                fieldDraft.value,
                resourceIndexReviewUnitFieldCardinality(unit, fieldId),
              );
        fieldOverrides.push({
          item_id: itemId,
          field_id: fieldId,
          replacement,
          provenance: humanFactProvenance(),
        });
      }
      if (
        itemId !== null &&
        itemDraft?.classificationTouched === true &&
        itemDraft.classificationId !== null
      ) {
        const provenance = humanFactProvenance();
        classificationOverrides.push({
          item_id: itemId,
          replacement: {
            status: "known",
            classification_id: itemDraft.classificationId,
            confidence_basis_points: 10_000,
            rationale: "Confirmed by the user",
            provenance,
          },
          provenance,
        });
      }
      if (itemId !== null && itemDraft?.indexingNoteTouched === true) {
        itemInstructionUpdates.push({
          item_id: itemId,
          indexing_note: itemDraft.indexingNote ?? "",
        });
      }
    }
    fieldOverrides.sort((left, right) => {
      const leftKey = `${left.item_id ?? ""}\0${left.field_id}`;
      const rightKey = `${right.item_id ?? ""}\0${right.field_id}`;
      return leftKey < rightKey ? -1 : leftKey > rightKey ? 1 : 0;
    });
    classificationOverrides.sort((left, right) =>
      left.item_id < right.item_id ? -1 : left.item_id > right.item_id ? 1 : 0,
    );
    itemInstructionUpdates.sort((left, right) =>
      left.item_id < right.item_id ? -1 : left.item_id > right.item_id ? 1 : 0,
    );
    decisions.push({
      entry_id: unit.entry_id,
      unit_id: unit.unit_id,
      payload_sha256: unit.payload_sha256,
      decision: {
        kind: "fact",
        payload: {
          structure_action: null,
          field_overrides: fieldOverrides,
          classification_overrides: classificationOverrides,
          item_instruction_updates: itemInstructionUpdates,
        },
      },
    });
  }
  return sortResourceIndexReviewSaveDecisions(decisions);
}

export function resourceIndexReviewSavableUnitCount(
  units: readonly ResourceIndexReviewUnitView[],
  draft: ResourceReviewDraft,
): number {
  const unitKeys = new Set<string>();
  for (const decision of [
    ...resourceIndexReviewDraftSaveDecisions(units, draft),
    ...resourceIndexReviewSaveDecisions(units, draft),
  ]) {
    unitKeys.add(`${decision.entry_id}\0${decision.unit_id}`);
  }
  return unitKeys.size;
}

type ResourceManagerViewProps = Readonly<{
  workspaceId?: string | null;
  ownerId?: string | null;
  runtime?: ResourceManagerRuntimePort;
  contentIndex?: ResourceContentIndexPort | undefined;
  indexingUnavailableReason?: string | undefined;
  onActivitySelectionChange?:
    | ((selection: ActivityObjectRef | null) => void)
    | undefined;
  onOpenComponent?: ExternalComponentOpenPort;
  onOpenStandardTasks?: () => void;
  initialPage?:
    | "overview"
    | "table"
    | "logic"
    | "external"
    | "knowledge"
    | "knowledge_pipeline"
    | "knowledge_base";
  initialIndexTarget?: ResourceManagerLogicIndexTargetResult | null;
}>;

function compactTechnicalValues(
  values: readonly (string | number | null | undefined)[],
): string {
  return values
    .filter(
      (value): value is string | number =>
        value !== null && value !== undefined && value !== "",
    )
    .join(" · ");
}

function localOverviewTechnicalSpecs(item: ResourceManagerResourceItem) {
  const result = {
    imageSpec: [] as string[],
    audioSpec: [] as string[],
    videoSpec: [] as string[],
    documentSpec: [] as string[],
    archiveSpec: [] as string[],
    softwareSpec: [] as string[],
  };
  for (const facet of item.script_facts.facets) {
    switch (facet.kind) {
      case "image":
        result.imageSpec.push(
          compactTechnicalValues([
            `${facet.width_px}×${facet.height_px}`,
            facet.bit_depth === null ? null : `${facet.bit_depth} bit`,
            facet.color_space,
            facet.frame_count === null ? null : `${facet.frame_count} 帧`,
          ]),
        );
        break;
      case "audio":
        result.audioSpec.push(
          compactTechnicalValues([
            facet.duration_ms === null
              ? null
              : `${Math.round(facet.duration_ms / 1_000)} 秒`,
            facet.container,
            facet.codec,
            facet.sample_rate_hz === null ? null : `${facet.sample_rate_hz} Hz`,
            facet.channels === null ? null : `${facet.channels} 声道`,
            facet.bitrate_bps === null
              ? null
              : `${Math.round(facet.bitrate_bps / 1_000)} kbps`,
          ]),
        );
        break;
      case "video":
        result.videoSpec.push(
          compactTechnicalValues([
            facet.duration_ms === null
              ? null
              : `${Math.round(facet.duration_ms / 1_000)} 秒`,
            facet.width_px === null || facet.height_px === null
              ? null
              : `${facet.width_px}×${facet.height_px}`,
            facet.container,
            facet.video_codec,
            facet.audio_codec,
            facet.frame_rate_numerator === null ||
            facet.frame_rate_denominator === null ||
            facet.frame_rate_denominator === 0
              ? null
              : `${(
                  facet.frame_rate_numerator / facet.frame_rate_denominator
                ).toFixed(2)} fps`,
          ]),
        );
        break;
      case "document":
        result.documentSpec.push(
          compactTechnicalValues([
            facet.format,
            facet.page_count === null ? null : `${facet.page_count} 页`,
            facet.encrypted === null
              ? null
              : facet.encrypted
                ? "已加密"
                : "未加密",
          ]),
        );
        break;
      case "archive":
        result.archiveSpec.push(
          compactTechnicalValues([
            facet.format,
            facet.entry_count === null ? null : `${facet.entry_count} 项`,
            facet.compressed_bytes === null
              ? null
              : `压缩 ${formatSize(facet.compressed_bytes)}`,
            facet.expanded_bytes === null
              ? null
              : `展开 ${formatSize(facet.expanded_bytes)}`,
          ]),
        );
        break;
      case "software":
        result.softwareSpec.push(
          compactTechnicalValues([
            facet.version,
            facet.platforms.join("、"),
            facet.architectures.join("、"),
            facet.installer_kind,
          ]),
        );
        break;
      case "generic":
        break;
    }
  }
  return {
    imageSpec: result.imageSpec.filter(Boolean).join("；"),
    audioSpec: result.audioSpec.filter(Boolean).join("；"),
    videoSpec: result.videoSpec.filter(Boolean).join("；"),
    documentSpec: result.documentSpec.filter(Boolean).join("；"),
    archiveSpec: result.archiveSpec.filter(Boolean).join("；"),
    softwareSpec: result.softwareSpec.filter(Boolean).join("；"),
  };
}

type LocalOverviewPublishedProjection = Readonly<{
  logicalFolders?: ReadonlyMap<number, string>;
  definition?: ContentIndexDefinition | null;
  indexedPackages?: Readonly<Record<string, Readonly<Record<string, ContentIndexView>>>>;
}>;

function localOverviewIndexText(value: ContentIndexValue | undefined): string {
  const uncertainty = contentUncertainty(value);
  if (uncertainty !== null) return uncertainty.note ? `待核实：${uncertainty.note}` : "待核实";
  return contentCellText(value);
}

function localOverviewPublishedFields(
  definition: ContentIndexDefinition | null | undefined,
  view: ContentIndexView | undefined,
  credentialRevision: number,
) {
  if (!definition || !view?.published || view.credential_revision !== credentialRevision) return null;
  const { values, references } = view;
  const summary = (role: "title" | "credits" | "intro") => {
    const field = contentSummaryField(definition, values, role);
    return field === undefined ? "" : localOverviewIndexText(values[field.id]);
  };
  const snapshots = references.filter(isIndexSnapshotReference).length;
  const sources = new Set(informationSourcesText(values.infoSources, values.wikiPages)
    ?.split(/\r?\n/u).flatMap((part) => {
      const url = webUrl(part);
      return url === null ? [] : [url.href];
    }));
  return {
    catalogTitle: contentTitle(definition, values, ""),
    catalogNames: summary("title"),
    responsible: summary("credits"),
    summary: summary("intro"),
    tags: contentTags(definition, values),
    category: classificationLines(definition, values).join(" · "),
    releaseTime: localOverviewIndexText(values.releaseYear),
    notes: localOverviewIndexText(values.notes),
    materials: indexMaterialCount(references),
    encyclopedia: [
      snapshots === 0 ? "" : `${snapshots} 份快照`,
      sources.size === 0 ? "" : `${sources.size} 条链接`,
    ].filter(Boolean).join(" · "),
  };
}

export function localOverviewPackages(
  resources: readonly ResourceManagerResourceInfo[],
  { logicalFolders, definition, indexedPackages }: LocalOverviewPublishedProjection = {},
): LocalResourceOverviewPackage[] {
  return resources.map((resource) => {
    const projections = localResourceTableRowProjections(resource);
    const rows = projections.map((projection) => {
      const item = projection.item;
      if (item === null) {
        return {
          entryId: resource.entry_id,
          resourceId: resource.resource_id,
          itemId: null,
          iconDescriptor: projection.iconDescriptor,
          name: projection.name,
          catalogTitle: "",
          catalogNames: "",
          responsible: projection.responsible,
          summary: "",
          tags: [],
          materials: null,
          notes: "",
          encyclopedia: "",
          comment: "",
          academicAssessment: "",
          originalTitle: "",
          translatedTitles: "",
          aliases: "",
          category: resource.category ?? "",
          releaseTime: "",
          publicIdentifiers: "",
          size: formatSize(resource.total_size_bytes),
          diskFolder: localOverviewDiskFolder(resource, null),
          modified: formatTime(
            resource.script_facts.folder_modified_at_unix_ms,
          ),
          formats: "",
          source: "",
          boundary: String(resource.script_facts.boundary_kind),
          imageSpec: "",
          audioSpec: "",
          videoSpec: "",
          documentSpec: "",
          archiveSpec: "",
          softwareSpec: "",
          diskLocation: resource.absolute_folder_path,
          indexingNote: "",
          statusLabel: projection.status.label,
          tone: projection.status.tone,
        };
      }
      const informationPreview = resourceItemInformationPreview(
        resource,
        item.item_id,
      );
      const published = localOverviewPublishedFields(
        definition,
        indexedPackages?.[resource.entry_id]?.[item.item_id],
        resource.credential_revision,
      );
      const technicalSpecs = localOverviewTechnicalSpecs(item);
      const status = published !== null && projection.status.tone !== "danger" && projection.status.tone !== "stale"
        ? { label: "信息索引完成", tone: "normal" as const }
        : projection.status;
      return {
        entryId: resource.entry_id,
        resourceId: resource.resource_id,
        itemId: item.item_id,
        iconDescriptor: projection.iconDescriptor,
        name: projection.name,
        catalogTitle: published?.catalogTitle ?? "",
        catalogNames: published?.catalogNames ?? "",
        responsible: published?.responsible ?? projection.responsible,
        summary: published?.summary ?? informationPreview?.resource_definition ?? "",
        tags: uniqueStrings(
          published?.tags ?? item.llm_semantics.tags,
          resourceItemUserMetadata(resource, item.item_id)?.tags ?? [],
        ),
        materials: published?.materials ?? null,
        notes: published?.notes ?? "",
        encyclopedia: published?.encyclopedia ?? informationPreview?.encyclopedia_article ?? "",
        comment: quotedSourcePreviewText(
          informationPreview?.comment ?? null,
          "评论作者",
        ),
        academicAssessment: quotedSourcePreviewText(
          informationPreview?.text_academic_assessment ?? null,
          "学术评价作者",
        ),
        originalTitle: resourceItemFactDisplay(
          resource,
          item.item_id,
          "identity.original_title",
        ),
        translatedTitles: resourceItemFactDisplay(
          resource,
          item.item_id,
          "identity.translated_titles",
        ),
        aliases: resourceItemFactDisplay(
          resource,
          item.item_id,
          "identity.short_or_former_titles",
        ),
        category: published?.category ?? projection.classificationId ?? "",
        releaseTime: published?.releaseTime ?? resourceItemFactDisplay(
          resource,
          item.item_id,
          "identity.release_time",
        ),
        publicIdentifiers: resourceItemFactDisplay(
          resource,
          item.item_id,
          "identity.stable_identifiers",
        ),
        size: formatSize(item.script_facts.total_size_bytes),
        diskFolder: localOverviewDiskFolder(resource, item),
        modified: formatTime(item.script_facts.modified_at_unix_ms),
        formats: item.script_facts.detected_formats.join("、"),
        source: item.source_labels.join("、"),
        boundary: item.boundary_kind === null ? "" : String(item.boundary_kind),
        ...technicalSpecs,
        diskLocation: resource.absolute_folder_path,
        indexingNote: item.indexing_note,
        statusLabel: status.label,
        tone: status.tone,
      };
    });
    return {
      entryId: resource.entry_id,
      packageName: resource.package_name,
      logicalFolder: logicalFolders?.get(resource.resource_id) ?? null,
      rows,
    };
  });
}

function LocalResourceOverviewSection({
  runtime,
  catalogState,
  contentIndex,
  preferenceScope,
  onView,
  onReadStatus,
}: Readonly<{
  runtime: ResourceManagerRuntimePort;
  catalogState: LocalResourceCatalogStoreSnapshot;
  contentIndex?: ResourceContentIndexPort | undefined;
  preferenceScope: string;
  onView: (target: ResourceManagerLogicIndexTargetResult) => void;
  onReadStatus: (
    status: Readonly<{
      readAtUnixMs: number | null;
      error: string | null;
      databasePublishedAtUnixMs: number | null;
    }>,
  ) => void;
}>) {
  useEffect(() => {
    const catalog = catalogState.catalog;
    const message =
      catalogState.error === null
        ? null
        : runtimeErrorText(catalogState.error, "本地资源信息表读取失败");
    onReadStatus({
      readAtUnixMs: catalog?.refreshedAtUnixMs ?? null,
      error: message,
      databasePublishedAtUnixMs: catalog?.databasePublishedAtUnixMs ?? null,
    });
  }, [catalogState.catalog, catalogState.error, onReadStatus]);

  const resources = catalogState.catalog?.resources ?? [];
  const error =
    catalogState.error === null
      ? null
      : runtimeErrorText(catalogState.error, "本地资源信息表读取失败");

  const { snapshot: logicSnapshot } = useResourceLogicStore(runtime);
  const logicEpoch = logicSnapshot.invalidationEpoch;
  const hasResources = resources.length > 0;
  const [locations, setLocations] = useState<Readonly<{
    runtime: ResourceManagerRuntimePort;
    epoch: number;
    labels: ReadonlyMap<number, string>;
  }> | null>(null);
  useEffect(() => {
    if (!hasResources) return;
    let active = true;
    // Read under the current owner; do not reuse another view's logic directory cache.
    void Promise.all([
      runtime.loadLogicFolderCatalog(),
      runtime.loadLogic({ scope: "all", folder_id: null }),
    ]).then(([folders, directory]) => {
      if (active) setLocations({ runtime, epoch: logicEpoch, labels: localOverviewFolderLabels(folders.folders, directory.packages) });
    }, () => {
      if (active) setLocations(null);
    });
    return () => { active = false; };
  }, [runtime, logicEpoch, hasResources, preferenceScope]);
  const logicalFolders = locations?.runtime === runtime && locations.epoch === logicEpoch
    ? locations.labels : undefined;
  const packageKey = useMemo(() => !contentIndex ? "[]" : JSON.stringify(resources.flatMap((resource) =>
    resource.items.length === 0 ? [] : [[resource.entry_id, resource.resource_id, resource.credential_revision,
      resource.items.map((item) => item.item_id)]],
  )), [contentIndex, resources]);
  const content = useResourceContentIndex(contentIndex, packageKey, { observe: false });
  const packages = useMemo(() => localOverviewPackages(resources, {
    ...(logicalFolders === undefined ? {} : { logicalFolders }),
    ...(contentIndex === undefined ? {} : { definition: content.definition, indexedPackages: content.packages }),
  }), [resources, logicalFolders, contentIndex, content.definition, content.packages]);
  const unreadIndexedPackages = resources.filter(({ entry_id }) => Object.hasOwn(content.packageErrors, entry_id)).length;
  const indexWarning = contentIndex === undefined ? null : [
    content.definitionError,
    unreadIndexedPackages === 0 ? null : `${unreadIndexedPackages} 个资源包未取得最新信息索引字段`,
  ].filter(Boolean).join(" · ");

  return (
    <LocalResourceOverviewTable
      key={preferenceScope}
      packages={packages}
      preferenceScope={preferenceScope}
      loading={catalogState.loading || (catalogState.catalog === null && error === null)}
      error={error}
      indexWarning={indexWarning}
      runtime={runtime}
      onView={(target) =>
        onView({
          entry_id: target.entryId,
          resource_id: target.resourceId,
          item_id: target.itemId,
        })
      }
    />
  );
}

function ResourceGlobalScopeConfirmationDialog({
  action,
  resourceCount,
  onClose,
  onConfirm,
}: Readonly<{
  action: ResourceManagerGlobalConfirmationAction;
  resourceCount: number;
  onClose: () => void;
  onConfirm: () => void;
}>) {
  const label =
    action === "refresh"
      ? "刷新"
      : action === "structure"
        ? "结构判断"
        : "删除缺失项";
  const structureAction = action === "structure";
  return (
    <div className="resource-manager__modal-layer">
      <section
        className="resource-manager__update-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="resource-global-scope-title"
      >
        <header>
          <div>
            <AlertTriangle size={18} aria-hidden="true" />
            <h2 id="resource-global-scope-title">确认全局操作</h2>
          </div>
          <button
            type="button"
            title="关闭"
            aria-label="关闭"
            onClick={onClose}
            {...effectAttributes("press_feedback")}
          >
            <X size={17} aria-hidden="true" />
          </button>
        </header>
        <div className="resource-manager__confirmation-copy">
          <strong>
            {structureAction
              ? `当前没有勾选资源，将在全部目录范围内${label}。`
              : `当前没有勾选资源，将对全部资源执行${label}。`}
          </strong>
          <span>
            {structureAction ? "目录范围" : "预计范围"}：{resourceCount} 个资源包
          </span>
          {structureAction ? (
            <span>
              {action === "structure" ? "跳过已有正式资源项的包；" : ""}
              跳过有活动任务或不可用的包。
            </span>
          ) : null}
          {action === "remove_missing" ? (
            <span>只删除资源目录中已确认缺失的记录，不删除磁盘文件。</span>
          ) : null}
        </div>
        <footer>
          <button
            type="button"
            onClick={onClose}
            {...effectAttributes("press_feedback")}
          >
            取消
          </button>
          <button
            type="button"
            onClick={onConfirm}
            {...effectAttributes("press_feedback")}
          >
            确认全局执行
          </button>
        </footer>
      </section>
    </div>
  );
}

function ResourceObsoleteFieldCleanupDialog({
  global,
  resourceCount,
  busy,
  onClose,
  onConfirm,
}: Readonly<{
  global: boolean;
  resourceCount: number;
  busy: boolean;
  onClose: () => void;
  onConfirm: () => void;
}>) {
  return (
    <div className="resource-manager__modal-layer">
      <section
        className="resource-manager__update-dialog"
        role="alertdialog"
        aria-modal="true"
        aria-labelledby="resource-obsolete-cleanup-title"
      >
        <header>
          <div>
            <AlertTriangle size={18} aria-hidden="true" />
            <h2 id="resource-obsolete-cleanup-title">确认校准过期字段</h2>
          </div>
          <button
            type="button"
            title="关闭"
            aria-label="关闭"
            disabled={busy}
            onClick={onClose}
            {...effectAttributes("press_feedback")}
          >
            <X size={17} aria-hidden="true" />
          </button>
        </header>
        <div className="resource-manager__confirmation-copy">
          <strong>
            {global
              ? "当前没有勾选资源，将校准全部资源。"
              : "将校准当前勾选的资源。"}
          </strong>
          <span>
            会从资源凭证中永久删除当前定义已经移除的旧字段。未手动迁移的旧内容会清空；不会自动迁移，也不会重新索引。
          </span>
          <span>操作范围：{resourceCount} 个资源包</span>
        </div>
        <footer>
          <button
            type="button"
            disabled={busy}
            onClick={onClose}
            {...effectAttributes("press_feedback")}
          >
            取消
          </button>
          <button
            type="button"
            disabled={busy}
            onClick={onConfirm}
            {...effectAttributes("press_feedback")}
          >
            {busy ? "正在校准" : "确认清空旧字段"}
          </button>
        </footer>
      </section>
    </div>
  );
}

export function ResourceManagerView({
  workspaceId,
  ownerId,
  runtime = resourceManagerRuntime,
  contentIndex,
  indexingUnavailableReason,
  onActivitySelectionChange,
  onOpenComponent,
  onOpenStandardTasks,
  initialPage = "overview",
  initialIndexTarget = null,
}: ResourceManagerViewProps) {
  const [primaryPage, setPrimaryPage] = useState<ResourceManagerPrimaryPage>(
    () =>
      initialPage === "external"
        ? "external"
        : initialPage === "knowledge" || initialPage === "knowledge_pipeline"
          ? "database"
          : initialPage === "knowledge_base"
            ? "knowledgeBase"
            : initialPage === "table"
              ? "local"
              : "overview",
  );
  const [overviewPage, setOverviewPage] = useState<ResourceManagerOverviewPage>(
    initialPage === "logic" ? "logic" : "index",
  );
  const [localPage, setLocalPage] = useState<ResourceManagerLocalPage>("table");
  const [localIndexTarget, setLocalIndexTarget] =
    useState<ResourceManagerLogicIndexTargetResult | null>(initialIndexTarget);
  const [externalTarget, setExternalTarget] =
    useState<ExternalIndexTarget | null>(null);
  const [localReviewDirty, setLocalReviewDirty] = useState(false);
  const [localSettingsDirty, setLocalSettingsDirty] = useState(false);
  const [indexSettingsDirty, setIndexSettingsDirty] = useState(false);
  const [contentReviewPending, setContentReviewPending] = useState(false);
  const contentReviewPendingId = useId();
  const [localOverviewReadStatus, setLocalOverviewReadStatus] = useState<
    Readonly<{
      readAtUnixMs: number | null;
      error: string | null;
      databasePublishedAtUnixMs: number | null;
    }>
  >({
    readAtUnixMs: null,
    error: null,
    databasePublishedAtUnixMs: null,
  });
  const [externalOverviewReadStatus, setExternalOverviewReadStatus] =
    useState<ExternalResourceReadStatus>({
      readAtUnixMs: null,
      error: null,
      sourceUpdatedAtUnixMs: null,
    });
  const handleLocalOverviewReadStatus = useCallback(
    (
      next: Readonly<{
        readAtUnixMs: number | null;
        error: string | null;
        databasePublishedAtUnixMs: number | null;
      }>,
    ) => {
      setLocalOverviewReadStatus((current) =>
        next.error === null ? next : { ...current, error: next.error },
      );
    },
    [],
  );
  const localCatalogStore = useMemo(
    () => localResourceCatalogStoreFor(runtime, ownerId, workspaceId),
    [ownerId, runtime, workspaceId],
  );
  const [localCatalogState, setLocalCatalogState] = useState<
    Readonly<{
      store: LocalResourceCatalogStore;
      snapshot: LocalResourceCatalogStoreSnapshot;
    }>
  >(() => ({
    store: localCatalogStore,
    snapshot: localCatalogStore.getSnapshot(),
  }));
  const localCatalogSnapshot =
    localCatalogState.store === localCatalogStore
      ? localCatalogState.snapshot
      : localCatalogStore.getSnapshot();
  const indexCatalogVersion = useMemo(
    () =>
      primaryPage === "database" || primaryPage === "knowledgeBase"
        ? settledIndexCatalogVersion(localCatalogSnapshot.catalog)
        : null,
    [primaryPage, localCatalogSnapshot.catalog],
  );
  const taskActivityStore = useMemo(
    () => resourceIndexActivityStoreFor(runtime, workspaceId),
    [runtime, workspaceId],
  );
  const [taskActivityState, setTaskActivityState] = useState<
    Readonly<{
      store: ResourceIndexActivityStore;
      snapshot: ResourceIndexActivityStoreSnapshot;
    }>
  >(() => ({
    store: taskActivityStore,
    snapshot: taskActivityStore.getSnapshot(),
  }));
  const taskActivity =
    taskActivityState.store === taskActivityStore
      ? taskActivityState.snapshot
      : taskActivityStore.getSnapshot();

  useEffect(() => {
    const attachment = localCatalogStore.attach((snapshot) =>
      setLocalCatalogState({ store: localCatalogStore, snapshot }),
    );
    return () => attachment.dispose();
  }, [localCatalogStore]);

  useEffect(() => {
    if (!(primaryPage === "overview" && overviewPage === "index")) {
      return undefined;
    }
    const attachment = taskActivityStore.attach(
      (snapshot) =>
        setTaskActivityState({ store: taskActivityStore, snapshot }),
      typeof document === "undefined" || document.visibilityState !== "hidden",
    );
    return () => attachment.dispose();
  }, [overviewPage, primaryPage, taskActivityStore]);

  const overviewTaskCounts = useMemo(() => {
    const activities = taskActivity.result?.activities;
    if (activities === undefined) return null;
    let waiting = 0;
    let running = 0;
    let review = 0;
    let failed = 0;
    for (const activity of activities) {
      const terminal = resourceIndexActivityTerminalStatus(activity);
      if (terminal === "failed") {
        failed += 1;
        continue;
      }
      if (terminal === "completed" || terminal === "cancelled") continue;
      if (activity.pending_classification_confirmation_total_count > 0) {
        review += 1;
        continue;
      }
      if (
        activity.batch.status === "queued" ||
        activity.batch.status === "waiting_for_channel" ||
        activity.progress.control.state === "paused" ||
        activity.progress.control.state === "pause_requested"
      ) {
        waiting += 1;
      } else if (resourceIndexActivityIsLive(activity)) {
        running += 1;
      }
    }
    return { waiting, running, review, failed };
  }, [taskActivity.result]);

  function confirmLeavingPrimary(): boolean {
    if (primaryPage === "local" && localReviewDirty) {
      return window.confirm("审核草稿有未保存的修改，确认离开本地资源吗？");
    }
    if ((primaryPage === "local" && localSettingsDirty) ||
        ((primaryPage === "database" || primaryPage === "knowledgeBase") && indexSettingsDirty)) {
      return window.confirm("设置有未保存的修改，确认离开当前页面吗？");
    }
    return true;
  }

  function navigatePrimary(next: ResourceManagerPrimaryPage): void {
    if (primaryPage === next || !confirmLeavingPrimary()) return;
    setPrimaryPage(next);
  }

  function openLocalIndex(target: ResourceManagerLogicIndexTargetResult): void {
    if (!confirmLeavingPrimary()) return;
    setLocalIndexTarget(target);
    setLocalPage("table");
    setPrimaryPage("local");
  }

  function navigateLocal(next: ResourceManagerLocalPage): void {
    if (next === localPage) return;
    if (
      localPage === "review" &&
      next !== "review" &&
      localReviewDirty &&
      !window.confirm(
        "当前审核草稿尚未同步到服务端，离开可能丢失未保存内容。确认离开当前审核页吗？",
      )
    ) {
      return;
    }
    if (localPage === "settings" && localSettingsDirty &&
        !window.confirm("索引设置有未保存的修改，确认离开当前页面吗？")) return;
    setLocalPage(next);
  }

  const preferenceScope = `${ownerId?.trim() || "owner-default"}:${workspaceId?.trim() || "workspace-main"}`;
  return (
    <div className="resource-manager__root">
      <nav
        className="resource-manager__primary-tabs"
        aria-label="资源管理器页面"
      >
        <button
          type="button"
          className={primaryPage === "overview" ? "is-active" : undefined}
          aria-current={primaryPage === "overview" ? "page" : undefined}
          onClick={() => navigatePrimary("overview")}
          {...effectAttributes("press_feedback")}
        >
          <House size={16} aria-hidden="true" />
          概览
        </button>
        <button
          type="button"
          className={primaryPage === "local" ? "is-active" : undefined}
          aria-current={primaryPage === "local" ? "page" : undefined}
          onClick={() => navigatePrimary("local")}
          {...effectAttributes("press_feedback")}
        >
          <Database size={16} aria-hidden="true" />
          本地资源
        </button>
        <button
          type="button"
          className={primaryPage === "external" ? "is-active" : undefined}
          aria-current={primaryPage === "external" ? "page" : undefined}
          onClick={() => navigatePrimary("external")}
          {...effectAttributes("press_feedback")}
        >
          <Globe2 size={16} aria-hidden="true" />
          外部资源
        </button>
        <button
          type="button"
          className={primaryPage === "database" ? "is-active" : undefined}
          aria-current={primaryPage === "database" ? "page" : undefined}
          onClick={() => navigatePrimary("database")}
          {...effectAttributes("press_feedback")}
        >
          <BrainCircuit size={16} aria-hidden="true" />
          数据库
        </button>
        <button
          type="button"
          className={primaryPage === "knowledgeBase" ? "is-active" : undefined}
          aria-current={primaryPage === "knowledgeBase" ? "page" : undefined}
          onClick={() => navigatePrimary("knowledgeBase")}
          {...effectAttributes("press_feedback")}
        >
          <BookOpenText size={16} aria-hidden="true" />
          知识库
        </button>
        {onOpenStandardTasks === undefined ? null : <button
          type="button"
          className="resource-manager__task-panel-trigger"
          title="查看资源侧任务状态"
          onClick={onOpenStandardTasks}
          {...effectAttributes("press_feedback")}
        >
          <ListTodo size={16} aria-hidden="true" />
          资源任务
        </button>}
      </nav>
      <div className="resource-manager__workspace">
        {primaryPage === "overview" ? (
          <>
            <nav
              className="resource-manager__secondary-tabs"
              aria-label="概览页面"
            >
              <button
                type="button"
                className={overviewPage === "index" ? "is-active" : undefined}
                aria-current={overviewPage === "index" ? "page" : undefined}
                onClick={() => setOverviewPage("index")}
                {...effectAttributes("press_feedback")}
              >
                资源索引表
              </button>
              <button
                type="button"
                className={overviewPage === "logic" ? "is-active" : undefined}
                aria-current={overviewPage === "logic" ? "page" : undefined}
                onClick={() => setOverviewPage("logic")}
                {...effectAttributes("press_feedback")}
              >
                资源逻辑管理
              </button>
            </nav>
            {overviewPage === "logic" ? (
              <ResourceLogicManagerPage
                runtime={runtime}
                {...(onOpenComponent === undefined ? {} : { onOpenComponent })}
                onViewInIndex={openLocalIndex}
                onLocateExternal={(target) => {
                  setExternalTarget(target);
                  setPrimaryPage("external");
                }}
              />
            ) : (
              <div className="resource-manager__overview resource-table-page">
                <LocalResourceOverviewSection
                  key={preferenceScope}
                  runtime={runtime}
                  catalogState={localCatalogSnapshot}
                  contentIndex={contentIndex}
                  preferenceScope={preferenceScope}
                  onView={openLocalIndex}
                  onReadStatus={handleLocalOverviewReadStatus}
                />
                <ExternalResourceOverviewTable
                  runtime={runtime}
                  preferenceScope={preferenceScope}
                  onReadStatus={setExternalOverviewReadStatus}
                  {...(onOpenComponent === undefined
                    ? {}
                    : { onOpenComponent })}
                />
                <section
                  className="resource-manager__overview-status"
                  aria-label="运行状态"
                >
                  <h2>运行状态</h2>
                  <dl>
                    <div>
                      <dt>索引活动记录</dt>
                      <dd>
                        {overviewTaskCounts === null
                          ? "未知"
                          : `等待 ${overviewTaskCounts.waiting} · 运行 ${overviewTaskCounts.running} · 待审核 ${overviewTaskCounts.review}`}
                      </dd>
                    </div>
                    <div>
                      <dt>活动记录中的失败</dt>
                      <dd>
                        {overviewTaskCounts === null
                          ? "未知"
                          : overviewTaskCounts.failed}
                      </dd>
                    </div>
                    <div>
                      <dt>本地目录更新时间</dt>
                      <dd>源未提供</dd>
                    </div>
                    <div>
                      <dt>本地表最近成功读取</dt>
                      <dd>
                        {localOverviewReadStatus.readAtUnixMs === null
                          ? "尚未成功读取"
                          : formatTime(localOverviewReadStatus.readAtUnixMs)}
                      </dd>
                    </div>
                    <div>
                      <dt>外部现存记录最近更新</dt>
                      <dd>
                        {externalOverviewReadStatus.sourceUpdatedAtUnixMs ===
                        null
                          ? "源未提供"
                          : formatTime(
                              externalOverviewReadStatus.sourceUpdatedAtUnixMs,
                            )}
                      </dd>
                    </div>
                    <div>
                      <dt>外部表最近成功读取</dt>
                      <dd>
                        {externalOverviewReadStatus.readAtUnixMs === null
                          ? "尚未成功读取"
                          : formatTime(externalOverviewReadStatus.readAtUnixMs)}
                      </dd>
                    </div>
                    <div>
                      <dt>数据库最近成功发布</dt>
                      <dd>
                        {localOverviewReadStatus.databasePublishedAtUnixMs ===
                        null
                          ? "未取得"
                          : formatTime(
                              localOverviewReadStatus.databasePublishedAtUnixMs,
                            )}
                      </dd>
                    </div>
                    <div>
                      <dt>知识库更新时间</dt>
                      <dd>未接入</dd>
                    </div>
                    <div>
                      <dt>读取异常</dt>
                      <dd>
                        {[
                          localOverviewReadStatus.error === null
                            ? null
                            : `本地：${localOverviewReadStatus.error}`,
                          externalOverviewReadStatus.error === null
                            ? null
                            : `外部：${externalOverviewReadStatus.error}`,
                          taskActivity.error === null
                            ? null
                            : `任务：${taskActivity.error}`,
                        ]
                          .filter((value): value is string => value !== null)
                          .join("；") || "无"}
                      </dd>
                    </div>
                  </dl>
                </section>
              </div>
            )}
          </>
        ) : primaryPage === "external" ? (
          <ExternalIndexView
            runtime={runtime}
            initialTarget={externalTarget}
            onKnowledgeSelectionChange={() => undefined}
            {...(onOpenComponent === undefined ? {} : { onOpenComponent })}
          />
        ) : primaryPage === "database" || primaryPage === "knowledgeBase" ? (
          <IndexCatalogVersion.Provider value={indexCatalogVersion}>
            {primaryPage === "database" ? (
              <ResourceDatabasePage
                key={preferenceScope}
                initialSettings={initialPage === "knowledge_pipeline"}
                onViewResource={openLocalIndex}
                onSettingsDirtyChange={setIndexSettingsDirty}
              />
            ) : (
              <ResourceKnowledgePage
                key={preferenceScope}
                onSettingsDirtyChange={setIndexSettingsDirty}
              />
            )}
          </IndexCatalogVersion.Provider>
        ) : (
          <>
            <nav
              className="resource-manager__secondary-tabs"
              aria-label="本地资源页面"
            >
              {(
                [
                  ["table", "资源索引表"],
                  ["settings", "索引设置"],
                  ["review", contentIndex ? "资源审查表" : "资源审核表"],
                ] as const
              ).map(([page, label]) => (
                <button
                  key={page}
                  type="button"
                  className={localPage === page ? "is-active" : undefined}
                  aria-current={localPage === page ? "page" : undefined}
                  data-review-pending={page === "review" && contentReviewPending || undefined}
                  aria-describedby={page === "review" && contentReviewPending ? contentReviewPendingId : undefined}
                  onClick={() => navigateLocal(page)}
                  {...effectAttributes("press_feedback")}
                >
                  {label}
                </button>
              ))}
              <span id={contentReviewPendingId} hidden>有待审项</span>
            </nav>
            <ResourceManagerIndexView
              key={preferenceScope}
              workspaceId={workspaceId}
              ownerId={ownerId}
              runtime={runtime}
              contentIndex={contentIndex}
              indexingUnavailableReason={indexingUnavailableReason}
              catalogStore={localCatalogStore}
              catalogProjection={localCatalogSnapshot.catalog}
              {...(onOpenComponent === undefined ? {} : { onOpenComponent })}
              onActivitySelectionChange={onActivitySelectionChange}
              onReviewDirtyChange={setLocalReviewDirty}
              onSettingsDirtyChange={setLocalSettingsDirty}
              onContentReviewPendingChange={setContentReviewPending}
              initialIndexTarget={localIndexTarget}
              initialOpenReviewStage={null}
              requestedPage={localPage}
              onRequestedPageChange={setLocalPage}
            />
          </>
        )}
      </div>
    </div>
  );
}

function ResourceManagerIndexView({
  workspaceId,
  ownerId,
  runtime,
  contentIndex,
  indexingUnavailableReason,
  catalogStore,
  catalogProjection,
  onOpenComponent,
  onActivitySelectionChange,
  onReviewDirtyChange,
  onSettingsDirtyChange,
  onContentReviewPendingChange,
  initialIndexTarget,
  initialOpenReviewStage,
  requestedPage,
  onRequestedPageChange,
}: Readonly<{
  workspaceId?: string | null | undefined;
  ownerId?: string | null | undefined;
  runtime: ResourceManagerRuntimePort;
  contentIndex?: ResourceContentIndexPort | undefined;
  indexingUnavailableReason?: string | undefined;
  catalogStore: LocalResourceCatalogStore;
  catalogProjection: LocalResourceCatalog | null;
  onOpenComponent?: ExternalComponentOpenPort;
  onActivitySelectionChange?:
    | ((selection: ActivityObjectRef | null) => void)
    | undefined;
  onReviewDirtyChange?: ((dirty: boolean) => void) | undefined;
  onSettingsDirtyChange?: ((dirty: boolean) => void) | undefined;
  onContentReviewPendingChange?: ((pending: boolean) => void) | undefined;
  initialIndexTarget: ResourceManagerLogicIndexTargetResult | null;
  initialOpenReviewStage: ResourceIndexReviewStage | null;
  requestedPage: ResourceManagerLocalPage;
  onRequestedPageChange: (page: ResourceManagerLocalPage) => void;
}>) {
  const informationIndexStatusId = useId();
  const [catalog, setCatalog] = useState<ResourceCatalogView | null>(null);
  const [busy, setBusy] = useState<ResourceManagerAction | null>("load");
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [activitySyncWarning, setActivitySyncWarning] = useState<string | null>(
    null,
  );
  const [catalogSyncWarning, setCatalogSyncWarning] = useState<string | null>(
    null,
  );
  const [selectedEntryIds, setSelectedEntryIds] = useState<Set<string>>(() =>
    initialIndexTarget === null
      ? new Set()
      : new Set([initialIndexTarget.entry_id]),
  );
  const [selectedItemKeys, setSelectedItemKeys] = useState<Set<string>>(() =>
    initialIndexTarget?.item_id === null ||
    initialIndexTarget?.item_id === undefined
      ? new Set()
      : new Set([
          resourceItemSelectionKey(
            initialIndexTarget.entry_id,
            initialIndexTarget.item_id,
          ),
        ]),
  );
  const [detailTarget, setDetailTarget] = useState<ResourceDetailTarget | null>(
    () =>
      initialIndexTarget === null
        ? null
        : {
            entryId: initialIndexTarget.entry_id,
            itemId: initialIndexTarget.item_id,
          },
  );
  const [showRemoveMissingConfirmation, setShowRemoveMissingConfirmation] =
    useState(false);
  const [showObsoleteCleanupConfirmation, setShowObsoleteCleanupConfirmation] =
    useState(false);
  const [pendingGlobalAction, setPendingGlobalAction] =
    useState<ResourceManagerGlobalConfirmationAction | null>(null);
  const [indexConfirmation, setIndexConfirmation] = useState<LocalIndexConfirmation | null>(null);
  const globalStructureCatalog = useRef<ResourceCatalogView | null>(null);
  const [stage1StructureEntryId, setStage1StructureEntryId] = useState<
    string | null
  >(null);
  const [stage1StructureContinuation, setStage1StructureContinuation] =
    useState<ResourceManagerStage1StructureContinuation | null>(null);
  const [invalidCredentialTarget, setInvalidCredentialTarget] =
    useState<InvalidCredentialResolutionTarget | null>(null);
  const [showCredentialTutorial, setShowCredentialTutorial] = useState(false);
  const [indexScheme, setIndexScheme] = useState<ResourceIndexScheme | null>(
    null,
  );
  const [reviewQueue, setReviewQueue] =
    useState<ResourceIndexReviewLoadResultView | null>(null);
  const [reviewQueueError, setReviewQueueError] = useState<string | null>(null);
  const [page, setPage] = useState<ResourceManagerPage>(
    initialOpenReviewStage === null ? requestedPage : "review",
  );
  const [reviewStage, setReviewStage] = useState<ResourceIndexReviewStage>(
    initialOpenReviewStage ?? "facts",
  );

  useEffect(() => {
    if (page === "pipeline" || page === requestedPage) return;
    setPage(requestedPage);
  }, [page, requestedPage]);
  const [stage1ReviewDraftDirty, setStage1ReviewDraftDirty] = useState(false);
  const [contentReviewDirty, setContentReviewDirty] = useState(false);
  const [reviewDraft, setReviewDraft] = useState<
    Map<string, ResourceReviewDraftItem>
  >(() => new Map());
  const [stage1DirectReviewDraft, setStage1DirectReviewDraft] = useState<
    Map<string, ResourceStage1DirectUnitDraft>
  >(() => new Map());
  const [stage1StructureReviewDraft, setStage1StructureReviewDraft] = useState<
    Map<string, ResourceStage1StructureReviewDraftItem>
  >(() => new Map());
  const [pipelineCatalog, setPipelineCatalog] =
    useState<ResourceIndexPipelineCatalog | null>(null);
  const [pipelineCatalogError, setPipelineCatalogError] = useState<
    string | null
  >(null);
  const [autoRefresh, setAutoRefresh] = useState(false);
  const [refreshIntervalSeconds, setRefreshIntervalSeconds] = useState(
    DEFAULT_REFRESH_INTERVAL_SECONDS,
  );
  const [documentVisible, setDocumentVisible] = useState(
    () =>
      typeof document === "undefined" || document.visibilityState !== "hidden",
  );
  const activityStore = useMemo(
    () => resourceIndexActivityStoreFor(runtime, workspaceId),
    [runtime, workspaceId],
  );
  const [indexActivityState, setIndexActivityState] = useState<
    Readonly<{
      store: ResourceIndexActivityStore;
      snapshot: ResourceIndexActivityStoreSnapshot;
    }>
  >(() => ({ store: activityStore, snapshot: activityStore.getSnapshot() }));
  const indexActivity =
    indexActivityState.store === activityStore
      ? indexActivityState.snapshot
      : activityStore.getSnapshot();
  const requestSequence = useRef(0);
  const catalogRef = useRef<ResourceCatalogView | null>(null);
  const catalogMutationEpochRef = useRef(0);
  const reviewMutationEpochRef = useRef(0);
  const reviewDraftDirtyRef = useRef(false);
  const stage1ReviewDraftChangeVersionRef = useRef(0);
  const stage1ReviewAutoSaveAttemptRef = useRef<string | null>(null);
  const stage1ReviewAutoSaveServerVersionRef = useRef<number | null>(null);
  const stage1FactDirectDraftDirtyRef = useRef(false);
  const stage1ReviewRecoveryAvailableRef = useRef<boolean | null>(null);
  const pendingStage1ReviewRecoveryRef =
    useRef<Stage1ReviewDraftRecovery | null>(
      readStage1ReviewRecovery(ownerId, workspaceId),
    );
  const catalogLoadInFlightRef = useRef<Promise<boolean> | null>(null);
  const catalogLoadQueuedRef = useRef<Promise<boolean> | null>(null);
  const busyRef = useRef<ResourceManagerAction | null>("load");
  const selectedEntryIdsRef = useRef<Set<string>>(
    initialIndexTarget === null
      ? new Set()
      : new Set([initialIndexTarget.entry_id]),
  );
  const selectedItemKeysRef = useRef<Set<string>>(
    initialIndexTarget?.item_id === null ||
      initialIndexTarget?.item_id === undefined
      ? new Set()
      : new Set([
          resourceItemSelectionKey(
            initialIndexTarget.entry_id,
            initialIndexTarget.item_id,
          ),
        ]),
  );
  const wholePackageEntryIdsRef = useRef<Set<string>>(
    initialIndexTarget === null || initialIndexTarget.item_id !== null
      ? new Set()
      : new Set([initialIndexTarget.entry_id]),
  );
  const detailTargetRef = useRef<ResourceDetailTarget | null>(
    initialIndexTarget === null
      ? null
      : {
          entryId: initialIndexTarget.entry_id,
          itemId: initialIndexTarget.item_id,
        },
  );
  const activityAttachmentRef = useRef<ReturnType<
    ResourceIndexActivityStore["attach"]
  > | null>(null);
  const previousBatchTerminalsRef = useRef<ReadonlyMap<
    string,
    ReturnType<typeof resourceIndexActivityTerminalStatus>
  > | null>(null);
  const pendingTerminalCatalogRefreshRef = useRef(false);
  const [terminalCatalogSyncRetry] = useState(() =>
    createResourceManagerTerminalCatalogSyncRetry(),
  );
  const setStage1ReviewDirty = useCallback((dirty: boolean) => {
    reviewDraftDirtyRef.current = dirty;
    setStage1ReviewDraftDirty(dirty);
  }, []);
  const applyReviewQueueMutation = useCallback(
    (
      review: ResourceIndexReviewLoadResultView,
      allowRecovery = false,
    ): void => {
      reviewMutationEpochRef.current += 1;
      if (allowRecovery) {
        const recovery = pendingStage1ReviewRecoveryRef.current;
        pendingStage1ReviewRecoveryRef.current = null;
        if (recovery !== null) {
          const queueMatches =
            recovery.queue_fence === stage1ReviewQueueFence(review);
          const directMatches =
            stage1RecoveryDirectQueueFence(recovery) ===
            stage1DirectReviewQueueFence(review);
          if (queueMatches || directMatches) {
            const directReviews = review.stage1_direct_reviews ?? [];
            const recoveredDirectEntries = new Map(recovery.direct_draft);
            const clearedUnsafePackageRejection =
              directMatches &&
              directReviews.some((projection) =>
                projection.units.some((unit) => {
                  if (unit.fact.target.target_kind !== "package") return false;
                  const candidate = recoveredDirectEntries.get(
                    resourceStage1DirectDraftKey(projection, unit),
                  );
                  return (
                    candidate !== undefined &&
                    resourceStage1DirectDraftRejectsUnit(candidate)
                  );
                }),
              );
            const factDirectDirty =
              directMatches &&
              (recovery.fact_direct_dirty ?? recovery.direct_draft.length > 0);
            const discardedLegacyLocalDecisions =
              queueMatches &&
              (recovery.structure_actions.length > 0 ||
                recovery.denied_unit_ids.length > 0);
            const activeRecoveryDirty =
              (queueMatches && recovery.review_draft.length > 0) ||
              factDirectDirty ||
              (queueMatches && recovery.direct_structure_draft.length > 0);
            stage1FactDirectDraftDirtyRef.current = factDirectDirty;
            setReviewQueue(review);
            setReviewDraft(
              queueMatches
                ? new Map(recovery.review_draft)
                : resourceIndexReviewDraftFromUnits(review.units),
            );
            setStage1DirectReviewDraft(
              directMatches
                ? resourceStage1DirectDraftFromRecovery(
                    directReviews,
                    recovery.direct_draft,
                  )
                : resourceStage1DirectDraftFromReviews(directReviews),
            );
            setStage1StructureReviewDraft(
              queueMatches
                ? new Map(recovery.direct_structure_draft)
                : resourceStage1StructureDraftFromReviews(
                    review.stage1_direct_structure_reviews ?? [],
                  ),
            );
            setStage1ReviewDirty(activeRecoveryDirty);
            if (!activeRecoveryDirty) {
              clearStage1ReviewRecovery(ownerId, workspaceId);
            }
            setReviewQueueError(null);
            const recoveryNotices = [
              activeRecoveryDirty ? "已恢复上次未完成的第一阶段审核草稿" : null,
              clearedUnsafePackageRejection
                ? "旧版包级排除决定已撤销，请重新审核包级字段"
                : null,
              discardedLegacyLocalDecisions
                ? "旧版局部结构和单元排除决定已清除；请使用完整资源结构表调整资源项"
                : null,
            ].filter((part): part is string => part !== null);
            setNotice(
              recoveryNotices.length > 0 ? recoveryNotices.join("；") : null,
            );
            return;
          }
          setNotice(
            "检测到旧版第一阶段审核草稿；当前队列已变化，旧草稿继续保留在本机恢复区但不会自动套用",
          );
        }
      }
      stage1FactDirectDraftDirtyRef.current = false;
      setStage1ReviewDirty(false);
      setReviewQueue(review);
      setReviewDraft(resourceIndexReviewDraftFromUnits(review.units));
      setStage1DirectReviewDraft(
        resourceStage1DirectDraftFromReviews(
          review.stage1_direct_reviews ?? [],
        ),
      );
      setStage1StructureReviewDraft(
        resourceStage1StructureDraftFromReviews(
          review.stage1_direct_structure_reviews ?? [],
        ),
      );
      setReviewQueueError(null);
    },
    [ownerId, setStage1ReviewDirty, workspaceId],
  );
  const beginAction = useCallback((action: ResourceManagerAction) => {
    if (busyRef.current !== null) return null;
    const sequence = requestSequence.current + 1;
    requestSequence.current = sequence;
    busyRef.current = action;
    setBusy(action);
    setError(null);
    setNotice(null);
    return sequence;
  }, []);

  const finishAction = useCallback((sequence: number) => {
    if (requestSequence.current !== sequence) return;
    busyRef.current = null;
    setBusy(null);
  }, []);

  const publishSelection = useCallback(
    (
      selection: Set<string>,
      resources: readonly ResourceManagerResourceInfo[],
    ) => {
      if (selection.size !== 1) {
        onActivitySelectionChange?.(null);
        return;
      }
      const entryId = selection.values().next().value;
      const resource = resources.find((item) => item.entry_id === entryId);
      onActivitySelectionChange?.(
        resource === undefined
          ? null
          : resourceActivitySelection([`resource-${resource.resource_id}`]),
      );
    },
    [onActivitySelectionChange],
  );

  const projectCatalog = useCallback(
    (next: ResourceCatalogView, preserveSelection: boolean) => {
      if (next === catalogRef.current && preserveSelection) return next;
      let nextSelection = new Set<string>();
      let nextItemSelection = new Set<string>();
      let nextWholePackageSelection = new Set<string>();
      if (preserveSelection) {
        if (next.credentialReadPending) {
          // An incomplete read cannot establish that a chosen package or item disappeared.
          nextSelection = selectedEntryIdsRef.current;
          nextItemSelection = selectedItemKeysRef.current;
          nextWholePackageSelection = wholePackageEntryIdsRef.current;
        } else {
          const entryIdsWithSelectedItems = new Set<string>();
          for (const resource of next.resources) {
            if (wholePackageEntryIdsRef.current.has(resource.entry_id)) {
              nextWholePackageSelection.add(resource.entry_id);
            }
            if (selectedItemKeysRef.current.size > 0) {
              for (const item of resource.items) {
                const key = resourceItemSelectionKey(resource.entry_id, item.item_id);
                if (selectedItemKeysRef.current.has(key)) {
                  nextItemSelection.add(key);
                  entryIdsWithSelectedItems.add(resource.entry_id);
                }
              }
            }
          }
          nextSelection = new Set(
            [...selectedEntryIdsRef.current].filter(
              (entryId) =>
                nextWholePackageSelection.has(entryId) ||
                entryIdsWithSelectedItems.has(entryId),
            ),
          );
        }
      }
      catalogRef.current = next;
      selectedEntryIdsRef.current = nextSelection;
      selectedItemKeysRef.current = nextItemSelection;
      wholePackageEntryIdsRef.current = nextWholePackageSelection;
      setCatalog(next);
      setSelectedEntryIds(nextSelection);
      setSelectedItemKeys(nextItemSelection);
      publishSelection(nextSelection, next.resources);
      const currentDetailTarget = detailTargetRef.current;
      if (currentDetailTarget !== null) {
        const currentResource = next.resources.find(
          (item) => item.entry_id === currentDetailTarget.entryId,
        );
        const itemStillExists =
          currentDetailTarget.itemId === null ||
          currentResource?.items.some(
            (item) => item.item_id === currentDetailTarget.itemId,
          ) === true;
        if (currentResource === undefined || !itemStillExists) {
          detailTargetRef.current = null;
          setDetailTarget(null);
        }
      }
      return next;
    },
    [publishSelection],
  );

  const applyCatalog = useCallback(
    (update: ResourceCatalogUpdate, preserveSelection: boolean) =>
      projectCatalog(
        catalogStore.publish({
          ...update,
          databasePublishedAtUnixMs:
            update.databasePublishedAtUnixMs ??
            catalogRef.current?.databasePublishedAtUnixMs ??
            null,
          credentialReadPending: update.credentialReadPending ?? false,
        }),
        preserveSelection,
      ),
    [catalogStore, projectCatalog],
  );

  useEffect(() => {
    if (
      catalogProjection !== null &&
      catalogStore.getSnapshot().catalog === catalogProjection
    ) {
      projectCatalog(catalogProjection, true);
    }
  }, [catalogProjection, catalogStore, projectCatalog]);

  const applySnapshot = useCallback(
    (snapshot: ResourceManagerSnapshot, preserveSelection: boolean) => {
      catalogMutationEpochRef.current += 1;
      applyCatalog(
        {
          scope: snapshot.scope,
          resources: snapshot.report.resources,
          refreshedAtUnixMs: snapshot.refreshed_at_unix_ms,
          databasePublishedAtUnixMs:
            catalogRef.current?.databasePublishedAtUnixMs ?? null,
          credentialReadPending: false,
        },
        preserveSelection,
      );
    },
    [applyCatalog],
  );

  const readHistoricalReview = useCallback(async (reviewMutationEpoch = reviewMutationEpochRef.current) => {
    try {
      let review: ResourceIndexReviewLoadResultView | null = null;
      for (const delayMs of [0, 100, 250]) {
        if (delayMs > 0) await new Promise((resolve) => setTimeout(resolve, delayMs));
        try {
          review = await runtime.loadIndexReview({});
          break;
        } catch (cause) {
          if (!(cause instanceof DesktopRuntimeError) || cause.code !== "resource.manager_refresh_in_progress" || delayMs === 250) throw cause;
        }
      }
      if (review === null) throw new Error("Historical resource review has no result");
      if (reviewMutationEpoch === reviewMutationEpochRef.current && !reviewDraftDirtyRef.current) applyReviewQueueMutation(review, true);
      return true;
    } catch (cause) {
      if (reviewMutationEpoch !== reviewMutationEpochRef.current || reviewDraftDirtyRef.current) return true;
      setReviewQueue(null);
      setStage1DirectReviewDraft(new Map());
      setStage1StructureReviewDraft(new Map());
      setReviewQueueError(`历史资源审查队列加载失败${cause instanceof DesktopRuntimeError ? `（${cause.code}）` : ""}`);
      return false;
    }
  }, [applyReviewQueueMutation, runtime]);

  const loadCatalog = useCallback(
    (preserveSelection: boolean): Promise<boolean> => {
      const active = catalogLoadInFlightRef.current;
      if (active !== null) {
        const queued = catalogLoadQueuedRef.current;
        if (queued !== null) return queued;
        let next: Promise<boolean>;
        next = active
          .catch(() => undefined)
          .then(() => {
            if (catalogLoadQueuedRef.current === next) {
              catalogLoadQueuedRef.current = null;
            }
            return loadCatalog(preserveSelection);
          });
        catalogLoadQueuedRef.current = next;
        return next;
      }

      const mutationEpoch = catalogMutationEpochRef.current;
      const reviewMutationEpoch = reviewMutationEpochRef.current;
      const catalogLoad =
        catalogRef.current === null
          ? catalogStore.load()
          : catalogStore.refresh();
      const pending = catalogLoad.then(async (result) => {
        const reviewAvailable = contentIndex !== undefined || await readHistoricalReview(reviewMutationEpoch);
        const current = catalogRef.current;
        const olderGeneration =
          current !== null &&
          current.scope.scan_scope_id === result.scope.scan_scope_id &&
          result.scope.generation < current.scope.generation;
        if (
          mutationEpoch === catalogMutationEpochRef.current &&
          !olderGeneration &&
          catalogStore.getSnapshot().catalog === result
        ) {
          projectCatalog(result, preserveSelection);
        }
        setCatalogSyncWarning(null);
        return reviewAvailable;
      });
      let tracked: Promise<boolean>;
      tracked = pending.finally(() => {
        if (catalogLoadInFlightRef.current === tracked) {
          catalogLoadInFlightRef.current = null;
        }
      });
      catalogLoadInFlightRef.current = tracked;
      return tracked;
    },
    [catalogStore, contentIndex, projectCatalog, readHistoricalReview],
  );

  useEffect(() => {
    let active = true;
    void loadCatalog(true)
      .catch((loadError) => {
        if (active) {
          setError(resourceManagerCommandFailureLabel(loadError, "load"));
        }
      })
      .finally(() => {
        if (!active) return;
        busyRef.current = null;
        setBusy(null);
      });
    return () => {
      active = false;
    };
  }, [initialIndexTarget, loadCatalog]);

  useEffect(() => {
    let active = true;
    void runtime
      .loadIndexScheme({})
      .then((result) => {
        if (!active) return;
        setIndexScheme(result.scheme);
      })
      .catch(() => {
        if (active) {
          setError("索引方案加载失败");
        }
      });
    return () => {
      active = false;
    };
  }, [runtime]);

  useEffect(() => {
    if (contentIndex?.settings) return;
    let active = true;
    void runtime
      .pipelineCatalog({})
      .then((result) => {
        if (!active) return;
        setPipelineCatalog(result);
        setPipelineCatalogError(null);
      })
      .catch(() => {
        if (active) setPipelineCatalogError("分类管道目录暂不可用");
      });
    return () => {
      active = false;
    };
  }, [runtime, contentIndex]);

  useEffect(() => {
    previousBatchTerminalsRef.current = null;
    pendingTerminalCatalogRefreshRef.current = false;
    terminalCatalogSyncRetry.cancel();
    const attachment = activityStore.attach(
      (snapshot) => setIndexActivityState({ store: activityStore, snapshot }),
      typeof document === "undefined" || document.visibilityState !== "hidden",
    );
    activityAttachmentRef.current = attachment;
    return () => {
      if (activityAttachmentRef.current === attachment) {
        activityAttachmentRef.current = null;
      }
      terminalCatalogSyncRetry.cancel();
      attachment.dispose();
    };
  }, [activityStore, terminalCatalogSyncRetry]);

  const refreshCurrent = useCallback(
    async (trigger: ResourceManagerRefreshTrigger) => {
      const catalogAtStart = catalogRef.current;
      if (catalogAtStart === null) return;
      const continueCredentialRead = catalogAtStart.credentialReadPending;
      if (continueCredentialRead && trigger === "automatic") return;
      const action = trigger === "manual" ? "refresh" : "automatic";
      const sequence = beginAction(action);
      if (sequence === null) return;
      try {
        if (continueCredentialRead) {
          const refreshed = await catalogStore.refresh();
          if (requestSequence.current !== sequence) return;
          applyCatalog(refreshed, true);
          setNotice(
            refreshed.credentialReadPending
              ? "资源凭证正在继续读取，当前先展示已完成的目录"
              : "资源凭证读取完成，资源目录已更新",
          );
          return;
        }
        const currentAfterLoad = catalogRef.current;
        if (currentAfterLoad === null) return;
        const selections = resourceManagerRefreshSelections(
          currentAfterLoad.resources,
          selectedEntryIdsRef.current,
        );
        if (
          selectedEntryIdsRef.current.size > 0 &&
          selections.length !== selectedEntryIdsRef.current.size
        ) {
          setError("部分所选资源包已经变化，请重新选择");
          return;
        }
        const result = await runtime.refresh({
          scan_scope_id: currentAfterLoad.scope.scan_scope_id,
          expected_generation: currentAfterLoad.scope.generation,
          selections,
        });
        if (requestSequence.current !== sequence) return;
        applySnapshot(result.snapshot, true);
        setNotice(
          `${trigger === "automatic" ? "已自动刷新" : "已刷新"}${selections.length > 0 ? ` ${selections.length} 个所选资源包` : "全部资源"}；${knownRefreshSummary(result.snapshot.report)}`,
        );
      } catch {
        if (requestSequence.current === sequence) {
          setError(
            trigger === "automatic"
              ? "自动刷新失败，将按当前间隔重试"
              : "资源管理器刷新失败",
          );
        }
      } finally {
        finishAction(sequence);
      }
    },
    [
      applyCatalog,
      applySnapshot,
      beginAction,
      catalogStore,
      finishAction,
      runtime,
    ],
  );

  useEffect(() => {
    if (typeof document === "undefined") return;
    const handleVisibilityChange = () => {
      setDocumentVisible(document.visibilityState !== "hidden");
    };
    document.addEventListener("visibilitychange", handleVisibilityChange);
    return () => {
      document.removeEventListener("visibilitychange", handleVisibilityChange);
    };
  }, []);

  useEffect(() => {
    activityAttachmentRef.current?.setVisible(documentVisible);
  }, [documentVisible]);

  useEffect(() => {
    if (
      indexActivity.error === null &&
      !indexActivity.loading &&
      !indexActivity.refreshing
    ) {
      setActivitySyncWarning(null);
    }
  }, [indexActivity.error, indexActivity.loading, indexActivity.refreshing]);

  useEffect(() => {
    if (indexActivity.result === null) return;
    const next = new Map(
      indexActivity.result.activities.map((activity) => [
        activity.batch.batch_id,
        resourceIndexActivityTerminalStatus(activity),
      ]),
    );
    const previous = previousBatchTerminalsRef.current;
    previousBatchTerminalsRef.current = next;
    if (
      previous !== null &&
      [...next].some(
        ([batchId, terminal]) => terminal !== null && terminal !== previous.get(batchId),
      )
    ) {
      terminalCatalogSyncRetry.cancel();
      pendingTerminalCatalogRefreshRef.current = true;
    }
    if (
      !pendingTerminalCatalogRefreshRef.current ||
      busy !== null ||
      terminalCatalogSyncRetry.isActive()
    ) {
      return;
    }
    terminalCatalogSyncRetry.start({
      load: async () => {
        await catalogStore.refresh();
      },
      onSuccess: () => {
        pendingTerminalCatalogRefreshRef.current = false;
        setCatalogSyncWarning(null);
      },
      onFailure: (loadError, attempt, maxAttempts) => {
        setCatalogSyncWarning(
          resourceManagerTerminalSyncFailureLabel(
            loadError,
            null,
            attempt,
            maxAttempts,
          ),
        );
      },
      onExhausted: () => {
        pendingTerminalCatalogRefreshRef.current = false;
      },
    });
  }, [busy, catalogStore, indexActivity.result, terminalCatalogSyncRetry]);

  useEffect(() => {
    if (
      !autoRefresh ||
      !documentVisible ||
      catalog === null ||
      catalog.credentialReadPending ||
      busy !== null ||
      page !== "table"
    ) {
      return;
    }
    const timer = window.setTimeout(() => {
      void refreshCurrent("automatic");
    }, refreshIntervalSeconds * 1_000);
    return () => window.clearTimeout(timer);
  }, [
    autoRefresh,
    busy,
    catalog,
    documentVisible,
    page,
    refreshCurrent,
    refreshIntervalSeconds,
  ]);

  async function chooseDirectory(action: ResourceManagerPickerAction) {
    const sequence = beginAction(action);
    if (sequence === null) return;
    try {
      const selection = await selectSystemFiles(
        resourceManagerDirectoryPickerRequest(
          action,
          `resource-manager-${action}-${sequence}`,
        ),
      );
      if (requestSequence.current !== sequence) return;
      if (selection.status === "cancelled") {
        setNotice("已取消选择");
        return;
      }
      const directory = selection.items[0];
      if (directory === undefined || directory.kind !== "directory") {
        throw new Error("resource.manager_directory_selection_invalid");
      }
      const result = await runtime.scan({
        directory_reference_id: directory.item_ref,
      });
      if (requestSequence.current !== sequence) return;
      if (result.status === "cancelled" || result.snapshot === null) {
        setNotice("未引入资源");
        return;
      }
      applySnapshot(result.snapshot, true);
      setNotice(resourceManagerImportNotice(result.snapshot.report));
    } catch (scanError) {
      if (requestSequence.current === sequence) {
        setError(resourceManagerCommandFailureLabel(scanError, "scan"));
      }
    } finally {
      finishAction(sequence);
    }
  }

  async function openPipelines() {
    const sequence = beginAction("pipeline");
    if (sequence === null) return;
    try {
      const result = await runtime.pipelineCatalog({});
      if (requestSequence.current !== sequence) return;
      setPipelineCatalog(result);
      setPipelineCatalogError(null);
      setPage("pipeline");
    } catch {
      if (requestSequence.current === sequence) {
        setPipelineCatalogError("分类管道目录暂不可用");
        setError("分类管道加载失败");
      }
    } finally {
      finishAction(sequence);
    }
  }

  async function acquireCredential() {
    const sequence = beginAction("credential");
    if (sequence === null) return;
    try {
      const result = await runtime.acquireCredential(
        resourceManagerCredentialAcquireRequest(),
      );
      if (requestSequence.current !== sequence) return;
      setShowCredentialTutorial(false);
      setNotice(
        result.credential_file_name === null
          ? "未获取资源凭证"
          : `空白模板 ${result.credential_file_name} 所在文件夹已打开，请复制模板到资源文件夹中`,
      );
    } catch {
      if (requestSequence.current === sequence) setError("资源凭证获取失败");
    } finally {
      finishAction(sequence);
    }
  }

  async function saveStructurePrompt(
    edit: ResourceStage1DirectPromptTemplateEditView,
  ): Promise<void> {
    if (indexScheme === null || edit.prompt_id !== "stage1.boundary") return;
    const sequence = beginAction("scheme");
    if (sequence === null) return;
    try {
      const request: ResourceIndexSchemeSaveRequest = {
        expected_revision: indexScheme.revision,
        profile_id: indexScheme.profile_id,
        default_max_output_tokens: indexScheme.default_max_output_tokens,
        stage1_task_timeout_seconds: indexScheme.stage1_task_timeout_seconds,
        prompt_edits: [],
        stage1_direct_prompt_edits: [edit],
        reset_stage1_direct_prompts: false,
        prompt: "",
        custom_fields: [...indexScheme.custom_fields],
        classification_definitions: [...indexScheme.classification_definitions],
        review_acknowledgements: [...indexScheme.review_acknowledgements],
      };
      const result = await runtime.saveIndexScheme(request);
      if (requestSequence.current !== sequence) return;
      setIndexScheme(result.scheme);
      setNotice("结构判断提示词已保存");
    } catch (saveError) {
      if (requestSequence.current !== sequence) return;
      setError(
        saveError instanceof DesktopRuntimeError
          ? `结构判断提示词保存失败（${saveError.code}）`
          : "结构判断提示词保存失败",
      );
    } finally {
      finishAction(sequence);
    }
  }

  async function submitStructureDetermination(
    reindex: boolean,
    shown: ResourceCatalogView,
    selected: ReadonlySet<string>,
    confirmedReindex: ReadonlySet<string> = new Set(),
  ) {
    const current = catalogRef.current;
    if (
      indexingUnavailableReason !== undefined ||
      current === null ||
      current.credentialReadPending ||
      indexScheme === null
    ) {
      return;
    }
    if (selectedItemKeysRef.current.size > 0) {
      setError("请仅勾选资源包");
      return;
    }
    const currentSelection = selectedEntryIdsRef.current;
    if (currentSelection.size !== selected.size || [...selected].some((id) => !currentSelection.has(id)) ||
        !sameStructureScope(shown, current, selected)) {
      setError("目录或勾选范围发生变化，没有提交结构判断；请重新确认");
      return;
    }
    const scoped = current.resources.filter(({ entry_id }) => selected.size === 0 || selected.has(entry_id));
    const fresh = new Set(scoped.filter((resource) => resource.items.length === 0 && structureSourceBlocker(resource) === null)
      .map(({ entry_id }) => entry_id));
    const rebuilt = new Set(reindex ? scoped.filter((resource) => confirmedReindex.has(resource.entry_id) &&
      resource.items.length !== 0 && structureReindexBlocker(resource) === null)
      .map(({ entry_id }) => entry_id) : []);
    if ((selected.size > 0 && fresh.size > LOCAL_INDEX_SELECTION_LIMIT) || rebuilt.size > LOCAL_INDEX_SELECTION_LIMIT) {
      setError(`显式结构判断每次最多接受 ${LOCAL_INDEX_SELECTION_LIMIT} 个资源包；请缩小勾选范围`);
      return;
    }
    const sequence = beginAction("index");
    if (sequence === null) return;
    const summary: ResourceManagerIndexResult = {
      batches: [], runs: [], skipped_current_count: 0, skipped_active_count: 0, skipped_unavailable_count: 0,
    };
    function register(result: ResourceManagerIndexResult): void {
      summary.batches.push(...result.batches);
      summary.runs.push(...result.runs);
      summary.skipped_current_count += result.skipped_current_count;
      summary.skipped_active_count += result.skipped_active_count;
      summary.skipped_unavailable_count += result.skipped_unavailable_count;
      if (result.batches.length > 0) catalogMutationEpochRef.current += 1;
      if (requestSequence.current === sequence) setNotice(resourceManagerStructureRegistrationNotice(summary));
    }
    const indexed = scoped.filter(({ items }) => items.length > 0);
    const conflict = reindex ? indexed.filter((resource) => !rebuilt.has(resource.entry_id)).length : 0;
    try {
      setNotice("正在登记结构判断请求");
      if (selected.size > 0) {
        summary.skipped_current_count = reindex ? 0 : indexed.length;
        for (const resource of scoped.filter(({ items }) => items.length === 0)) {
          if (resource.source_issue !== null || resource.status === 6) summary.skipped_unavailable_count += 1;
          else if (structureSourceBlocker(resource) !== null) summary.skipped_active_count += 1;
        }
      }
      // [] is the native all-packages selector. Use it only for the confirmed
      // global ordinary pass, whose native implementation skips existing items.
      if (fresh.size > 0 || (selected.size === 0 && rebuilt.size === 0)) {
        register(await runtime.index(resourceManagerAutomaticIndexRequest(current.scope, "", indexScheme.revision, 0,
          "facts_only", selected.size === 0 ? [] : resourceManagerStage1PackageSelections(current.resources, fresh, new Set()), true, false)));
      }
      if (requestSequence.current !== sequence) return;
      if (rebuilt.size > 0) {
        const next = summary.batches.length > 0 ? projectCatalog(await catalogStore.refresh(), true) : current;
        if (requestSequence.current !== sequence) return;
        if (!sameStructureScope(current, next, rebuilt) || next.resources.some((resource) =>
          rebuilt.has(resource.entry_id) && structureSourceBlocker(resource) !== null)) {
          throw new Error("resource.structure_reindex_scope_changed");
        }
        if (selected.size === 0) summary.skipped_current_count = 0;
        register(await runtime.index(resourceManagerAutomaticIndexRequest(next.scope, "", indexScheme.revision, 0,
          "facts_only", resourceManagerStage1PackageSelections(next.resources, rebuilt, new Set()), true, true)));
      }
      if (requestSequence.current !== sequence) return;
      setNotice(resourceManagerStructureRegistrationNotice(summary) + (conflict ? `；${conflict} 包受保护，未登记重做。` : ""));
    } catch (indexError) {
      if (requestSequence.current !== sequence) return;
      setError(indexError instanceof Error && indexError.message === "resource.structure_reindex_scope_changed"
        ? "待重新判断的资源包发生变化，未继续提交重做部分；请重新确认范围"
        : resourceManagerStructureSubmissionFailureLabel(indexError));
    } finally {
      try {
        if (summary.batches.length > 0 && requestSequence.current === sequence) {
          try {
            await activityStore.refresh();
            if (requestSequence.current === sequence) setActivitySyncWarning(null);
          } catch (cause) {
            if (requestSequence.current === sequence) setActivitySyncWarning(
              `资源侧已登记，但任务状态同步失败；系统将自动重试（${
                cause instanceof DesktopRuntimeError ? cause.code : "resource.index_activity_sync_failed"
              }）`,
            );
          }
          if (requestSequence.current === sequence) {
            try {
              await catalogStore.refresh();
              if (requestSequence.current === sequence) setCatalogSyncWarning(null);
            } catch (cause) {
              if (requestSequence.current === sequence) setCatalogSyncWarning(
                `资源侧已登记，但资源列表刷新失败；不会重复提交任务（${
                  cause instanceof DesktopRuntimeError ? cause.code : "resource.manager_catalog_sync_failed"
                }）`,
              );
            }
          }
        }
      } finally {
        finishAction(sequence);
      }
    }
  }

  async function applyFactPatch(
    resource: ResourceManagerResourceInfo,
    fieldOverrides: ResourceIndexFactOverridePatch[],
    classificationOverrides: ResourceIndexClassificationOverridePatch[],
    itemInstructionUpdates: readonly ResourceIndexItemInstructionPatchView[] = [],
  ): Promise<ResourceIndexFactPatchResult> {
    const patchRequest = resourceManagerFactPatchRequest(
      resource,
      fieldOverrides,
      classificationOverrides,
      itemInstructionUpdates,
    );
    if (patchRequest === null) {
      setError("当前资源没有可修正的事实索引快照");
      throw new Error("resource.index_fact_patch_target_unavailable");
    }
    const sequence = beginAction("fact_patch");
    if (sequence === null) {
      throw new Error("resource.manager_busy");
    }
    try {
      const result = await runtime.patchIndexFacts(patchRequest);
      if (requestSequence.current !== sequence) {
        throw new Error("resource.manager_session_interrupted");
      }
      if (result.disposition === "revision_conflict") {
        setError("事实索引已在其他位置更新，已重新载入最新内容，请再次修改");
        await loadCatalog(true);
        throw new Error("resource.index_fact_patch_revision_conflict");
      }
      catalogMutationEpochRef.current += 1;
      await loadCatalog(true);
      if (requestSequence.current !== sequence) {
        throw new Error("resource.manager_session_interrupted");
      }
      setNotice("人工修正已写入资源凭证");
      return result;
    } catch (patchError) {
      if (
        requestSequence.current === sequence &&
        !(
          patchError instanceof Error &&
          patchError.message === "resource.index_fact_patch_revision_conflict"
        )
      ) {
        const code =
          patchError instanceof DesktopRuntimeError ? patchError.code : null;
        setError(
          code === "resource.index_fact_patch_revision_changed"
            ? "事实索引已变化，请刷新后重试"
            : code === "resource.index_fact_patch_index_active"
              ? "资源正在索引，完成或暂停后才能人工修正"
              : code === "resource.index_fact_patch_contract_invalid"
                ? "填写内容不符合当前字段或分类定义；旧字段可以保留或撤销，但不能写入新的无效值"
                : code === "resource.index_fact_patch_script_immutable"
                  ? "脚本事实只读，未写入任何修改"
                  : "人工修正保存失败，未更改目录记录",
        );
      }
      throw patchError;
    } finally {
      finishAction(sequence);
    }
  }

  async function handleTableClassificationChange(
    resource: ResourceManagerResourceInfo,
    itemId: string,
    classificationId: string | null,
  ): Promise<void> {
    const now = Date.now();
    const provenance = {
      kind: "human_override" as const,
      producer_id: "resource.manager",
      run_id: null,
      model_ref: null,
      source_urls: [],
      recorded_at_unix_ms: now,
    };
    const override = {
      item_id: itemId,
      replacement:
        classificationId === null
          ? null
          : {
              status: "known" as const,
              classification_id: classificationId,
              confidence_basis_points: null,
              rationale: null,
              provenance,
            },
      provenance,
    };
    try {
      await applyFactPatch(resource, [], [override], []);
    } catch {
      // applyFactPatch already surfaces the error.
    }
  }

  async function removeMissingSelected() {
    const current = catalogRef.current;
    if (current === null) return;
    const targetEntryIds =
      selectedEntryIds.size > 0
        ? new Set(
            current.resources
              .filter(
                (resource) =>
                  selectedEntryIds.has(resource.entry_id) &&
                  resourceManagerCanRemoveMissing(resource),
              )
              .map((resource) => resource.entry_id),
          )
        : new Set(
            current.resources
              .filter(resourceManagerCanRemoveMissing)
              .map((resource) => resource.entry_id),
          );
    const removeRequest = resourceManagerRemoveMissingRequest(
      current.scope,
      current.resources,
      targetEntryIds,
    );
    if (
      removeRequest.selections.length === 0 ||
      removeRequest.selections.length !== targetEntryIds.size
    ) {
      setError("选定范围内没有可删除的缺失记录，请刷新后重试");
      return;
    }
    const sequence = beginAction("remove_missing");
    if (sequence === null) return;
    try {
      const result = await runtime.removeMissing(removeRequest);
      if (requestSequence.current !== sequence) return;
      catalogMutationEpochRef.current += 1;
      applyCatalog(
        {
          scope: result.scope,
          resources: result.resources,
          refreshedAtUnixMs: result.removed_at_unix_ms,
        },
        true,
      );
      setShowRemoveMissingConfirmation(false);
      setNotice(
        `已从资源目录删除 ${result.removed_entry_ids.length} 条缺失记录；未删除任何磁盘文件`,
      );
    } catch (removeError) {
      if (requestSequence.current !== sequence) return;
      const code =
        removeError instanceof DesktopRuntimeError ? removeError.code : null;
      setError(
        code === "resource.manager_missing_selection_changed"
          ? "文件状态已变化，未删除任何记录，请刷新后重试"
          : code === "resource.manager_catalog_stale"
            ? "资源目录已变化，未删除任何记录，请刷新后重试"
            : "缺失记录删除失败，未删除任何记录",
      );
      void loadCatalog(true).catch(() => undefined);
    } finally {
      finishAction(sequence);
    }
  }

  async function cleanupObsoleteFields(): Promise<void> {
    const current = catalogRef.current;
    if (current === null || current.credentialReadPending) return;
    const selections = resourceManagerObsoleteFieldCleanupSelections(
      current.resources,
      selectedEntryIds,
      selectedItemKeys,
      wholePackageEntryIdsRef.current,
    );
    if (selections.length === 0) {
      setError("选定范围已经变化，请重新选择");
      return;
    }
    const sequence = beginAction("cleanup_obsolete");
    if (sequence === null) return;
    const outcomes: Awaited<
      ReturnType<ResourceManagerRuntimePort["cleanupObsoleteFields"]>
    >["outcomes"] = [];
    let catalogGeneration = current.scope.generation;
    let processedSelectionCount = 0;
    let catalogRefreshRequired = false;
    let catalogRefreshErrorCode: string | null = null;
    let batchError: unknown | null = null;
    let credentialRecoverySelections: ResourceManagerForceUpdateSelection[] =
      [];
    try {
      for (const batch of resourceManagerObsoleteFieldCleanupBatches(
        selections,
      )) {
        let result: Awaited<
          ReturnType<ResourceManagerRuntimePort["cleanupObsoleteFields"]>
        >;
        try {
          result = await runtime.cleanupObsoleteFields({
            expected_catalog_generation: catalogGeneration,
            selections: batch,
          });
        } catch (cleanupError) {
          batchError = cleanupError;
          credentialRecoverySelections = batch.map((selection) => ({
            entry_id: selection.entry_id,
            expected_revision: selection.expected_record_revision,
          }));
          break;
        }
        if (requestSequence.current !== sequence) return;
        outcomes.push(...result.outcomes);
        processedSelectionCount += batch.length;
        catalogGeneration = result.catalog_generation;
        if (result.catalog_refresh_required) {
          catalogRefreshRequired = true;
          catalogRefreshErrorCode = result.catalog_error_code;
          credentialRecoverySelections = batch.map((selection) => ({
            entry_id: selection.entry_id,
            expected_revision: selection.expected_record_revision,
          }));
          break;
        }
      }
      if (requestSequence.current !== sequence) return;
      const outcomeByEntryId = new Map(
        outcomes.flatMap((outcome) =>
          outcome.resource_projection_refresh_required
            ? []
            : [[outcome.resource.entry_id, outcome] as const],
        ),
      );
      const nextResources = current.resources.map(
        (resource) =>
          outcomeByEntryId.get(resource.entry_id)?.resource ?? resource,
      );
      if (outcomes.length > 0) {
        catalogMutationEpochRef.current += 1;
        applyCatalog(
          {
            scope: {
              ...current.scope,
              generation: catalogGeneration,
            },
            resources: nextResources,
            refreshedAtUnixMs: Date.now(),
          },
          true,
        );
        setShowObsoleteCleanupConfirmation(false);
      }
      const applied = outcomes.filter(
        (outcome) => outcome.disposition === "applied",
      );
      const failed = outcomes.filter(
        (outcome) => outcome.disposition === "failed",
      );
      const retainedEmptyFieldItems = failed.filter(
        (outcome) =>
          outcome.error_code ===
          "resource.obsolete_fields.item_cleanup_would_remove_all_fields",
      );
      const removedFields = applied.reduce(
        (count, outcome) => count + outcome.removed_field_count,
        0,
      );
      const removedDefinitions = applied.reduce(
        (count, outcome) => count + outcome.removed_definition_count,
        0,
      );
      const remainingSelectionCount =
        selections.length - processedSelectionCount;
      setNotice(
        applied.length === 0
          ? outcomes.some((outcome) => outcome.disposition === "no_changes")
            ? "已完成检查的资源没有需要清理的旧字段"
            : null
          : `已校准 ${applied.length} 个资源包，清除 ${removedFields} 个旧字段值和 ${removedDefinitions} 个旧定义${
              remainingSelectionCount > 0
                ? `；剩余 ${remainingSelectionCount} 个资源包暂未处理`
                : ""
            }`,
      );
      if (failed.length > 0) {
        setError(
          retainedEmptyFieldItems.length > 0
            ? `部分资源项清理后将没有任何字段，已保留；请先填写当前字段后再校准${
                failed.length > retainedEmptyFieldItems.length
                  ? `。另有 ${failed.length - retainedEmptyFieldItems.length} 个资源包未能校准`
                  : ""
              }`
            : `${failed.length} 个资源包未能校准，其他资源的处理结果已保留`,
        );
      }
      if (batchError !== null) {
        const code =
          batchError instanceof DesktopRuntimeError ? batchError.code : null;
        setError(
          outcomes.length === 0
            ? code === "resource.manager_catalog_stale"
              ? "资源目录已经变化，请刷新后重试"
              : "旧字段校准失败，未将失败项显示为已清理"
            : `已保留完成批次的校准结果；剩余 ${remainingSelectionCount} 个资源包暂未处理${
                code === "resource.manager_catalog_stale"
                  ? "，资源目录已经变化"
                  : ""
              }`,
        );
      } else if (catalogRefreshRequired) {
        setCatalogSyncWarning(
          `旧字段已从凭证清理，但资源目录需要重新校准；剩余 ${remainingSelectionCount} 个资源包暂未处理`,
        );
      }
      if (outcomes.length > 0 || batchError !== null) {
        try {
          if (catalogRefreshRequired || batchError !== null) {
            const recovery = await runtime.refresh({
              scan_scope_id: current.scope.scan_scope_id,
              expected_generation: catalogGeneration,
              selections: credentialRecoverySelections,
            });
            if (requestSequence.current !== sequence) return;
            applySnapshot(recovery.snapshot, true);
          }
          const refreshed = await catalogStore.refresh();
          if (requestSequence.current === sequence) {
            applyCatalog(refreshed, true);
            if (!catalogRefreshRequired || remainingSelectionCount === 0) {
              setCatalogSyncWarning(null);
            } else {
              setCatalogSyncWarning(
                `资源目录已重新校准；剩余 ${remainingSelectionCount} 个资源包暂未处理，请再次执行校准`,
              );
            }
          }
        } catch (refreshError) {
          if (requestSequence.current === sequence) {
            const code =
              catalogRefreshErrorCode ??
              (refreshError instanceof DesktopRuntimeError
                ? refreshError.code
                : "resource.manager_catalog_sync_failed");
            setCatalogSyncWarning(
              applied.length > 0 || catalogRefreshRequired
                ? `旧字段已清理，但资源列表回读失败（${code}）`
                : batchError !== null
                  ? `校准结果未能确认，资源凭证回读失败（${code}）`
                  : `旧字段检查已完成，但资源列表回读失败（${code}）`,
            );
          }
        }
      }
    } finally {
      finishAction(sequence);
    }
  }

  async function resolveInvalidCredential() {
    const current = catalogRef.current;
    const target = invalidCredentialTarget;
    if (current === null || target === null) return;
    const resource = current.resources.find(
      (candidate) => candidate.entry_id === target.entryId,
    );
    if (resource === undefined) {
      setInvalidCredentialTarget(null);
      setError("资源目录已变化，请刷新后重试");
      return;
    }
    const sequence = beginAction("invalid_credential");
    if (sequence === null) return;
    try {
      const result = await runtime.resolveInvalidCredential({
        scan_scope_id: current.scope.scan_scope_id,
        expected_generation: current.scope.generation,
        entry_id: resource.entry_id,
        expected_record_revision: resource.record_revision,
        action: target.action,
      });
      if (requestSequence.current !== sequence) return;
      catalogMutationEpochRef.current += 1;
      applyCatalog(
        {
          scope: result.scope,
          resources: result.resources,
          refreshedAtUnixMs: result.resolved_at_unix_ms,
        },
        true,
      );
      setInvalidCredentialTarget(null);
      setDetailTarget(null);
      setNotice(
        target.action === "delete"
          ? "已删除所选错误凭证及其目录记录"
          : "已用同一资源身份覆写为空白凭证，可重新索引",
      );
    } catch (resolveError) {
      if (requestSequence.current !== sequence) return;
      const code =
        resolveError instanceof DesktopRuntimeError ? resolveError.code : null;
      setError(
        code === "resource.manager_credential_source_changed"
          ? "凭证在确认后发生变化，未执行操作；请刷新后重试"
          : code === "resource.manager_credential_action_not_allowed"
            ? "该凭证不允许执行所选操作"
            : code === "resource.manager_review_pending"
              ? "请先完成资源审查表，再处理错误凭证"
              : target.action === "delete"
                ? "错误凭证删除失败，未更改目录记录"
                : "错误凭证覆写失败，原文件仍被保留",
      );
      void loadCatalog(true).catch(() => undefined);
    } finally {
      finishAction(sequence);
    }
  }

  function updateSelection(entryId: string, checked: boolean) {
    const packageItemKeys = new Set(
      resources
        .find((resource) => resource.entry_id === entryId)
        ?.items.map((item) =>
          resourceItemSelectionKey(entryId, item.item_id),
        ) ?? [],
    );
    const next = resourceManagerNextPackageSelection(
      {
        selectedEntryIds: selectedEntryIdsRef.current,
        selectedItemKeys: selectedItemKeysRef.current,
        wholePackageEntryIds: wholePackageEntryIdsRef.current,
      },
      entryId,
      packageItemKeys,
      checked,
    );
    selectedEntryIdsRef.current = next.selectedEntryIds;
    selectedItemKeysRef.current = next.selectedItemKeys;
    wholePackageEntryIdsRef.current = next.wholePackageEntryIds;
    setSelectedEntryIds(next.selectedEntryIds);
    setSelectedItemKeys(next.selectedItemKeys);
    publishSelection(next.selectedEntryIds, catalog?.resources ?? []);
  }

  function updateAllSelection(checked: boolean) {
    const next = checked
      ? new Set((catalog?.resources ?? []).map((resource) => resource.entry_id))
      : new Set<string>();
    selectedEntryIdsRef.current = next;
    wholePackageEntryIdsRef.current = new Set(next);
    selectedItemKeysRef.current = new Set();
    setSelectedEntryIds(next);
    setSelectedItemKeys(new Set());
    publishSelection(next, catalog?.resources ?? []);
  }

  function updateItemSelection(
    entryId: string,
    itemId: string,
    checked: boolean,
  ) {
    const key = resourceItemSelectionKey(entryId, itemId);
    const packageItemKeys = new Set(
      resources
        .find((resource) => resource.entry_id === entryId)
        ?.items.map((item) =>
          resourceItemSelectionKey(entryId, item.item_id),
        ) ?? [],
    );
    const next = resourceManagerNextItemSelection(
      {
        selectedEntryIds: selectedEntryIdsRef.current,
        selectedItemKeys: selectedItemKeysRef.current,
        wholePackageEntryIds: wholePackageEntryIdsRef.current,
      },
      entryId,
      key,
      packageItemKeys,
      checked,
      contentIndex !== undefined,
    );
    selectedEntryIdsRef.current = next.selectedEntryIds;
    selectedItemKeysRef.current = next.selectedItemKeys;
    wholePackageEntryIdsRef.current = next.wholePackageEntryIds;
    setSelectedEntryIds(next.selectedEntryIds);
    setSelectedItemKeys(next.selectedItemKeys);
    publishSelection(next.selectedEntryIds, catalog?.resources ?? []);
  }

  const resources = useMemo(
    () => catalog?.resources ?? [],
    [catalog?.resources],
  );
  const [showLegacyReview, setShowLegacyReview] = useState(false);
  const contentPackageKey = useMemo(() => !contentIndex ? "[]" : JSON.stringify(resources
    .filter((resource) => resource.items.length > 0)
    .map((resource) => [resource.entry_id, resource.resource_id, resource.credential_revision,
      resource.items.map((item) => item.item_id)])), [contentIndex, resources]);
  const contentState = useResourceContentIndex(contentIndex, contentPackageKey, {
    readPublishedCatalog: () => catalogStore.refresh(),
  });
  const contentUse = useMemo(() => createResourceUseCoordinator(onOpenComponent), [onOpenComponent]);
  const contentPackages = useMemo(() => contentIndex === undefined ? [] : resources.map((resource) => ({
    entryId: resource.entry_id,
    resourceId: resource.resource_id,
    name: resource.package_name,
    size: formatSize(resource.total_size_bytes),
    items: localResourceTableRowProjections(resource).flatMap((row) =>
      row.itemId === null ? [] : [{
        target: { entry_id: resource.entry_id, resource_id: resource.resource_id, item_id: row.itemId },
        name: row.name,
        packageName: resource.package_name,
        credentialRevision: resource.credential_revision,
        icon: row.iconDescriptor === null ? null : <ResourceItemIcon descriptor={row.iconDescriptor} runtime={runtime}
          entryId={resource.entry_id} itemId={row.itemId} size={16} />,
      }]),
  })), [contentIndex, resources, runtime]);
  const selectedContentItems = resourceManagerSelectedContentItems(contentPackages, selectedItemKeys, wholePackageEntryIdsRef.current);
  const resourcesByEntry = useMemo(() => new Map(resources.map((resource) => [resource.entry_id, resource])), [resources]);
  const getItemLocalFacts = useCallback((target: ContentIndexTarget) => {
    const resource = resourcesByEntry.get(target.entry_id);
    const item = resource?.items.find(({ item_id }) => item_id === target.item_id);
    return resource?.resource_id === target.resource_id && item ? contentItemLocalFacts(resource, item) : undefined;
  }, [resourcesByEntry]);
  const hasContentReviewPending = catalog?.credentialReadPending === false && contentPackages.some(({ entryId, items }) =>
    !Object.hasOwn(contentState.packageErrors, entryId) && items.some(({ target, credentialRevision }) => {
      const view = contentState.packages[entryId]?.[target.item_id];
      return view?.candidate != null && view.credential_revision === credentialRevision;
    }));
  useEffect(() => {
    onContentReviewPendingChange?.(hasContentReviewPending);
  }, [hasContentReviewPending, onContentReviewPendingChange]);
  useEffect(() => () => onContentReviewPendingChange?.(false), [onContentReviewPendingChange]);
  const reviewPackageNamesByEntryId = useMemo(
    () =>
      new Map(
        resources.map((resource) => [resource.entry_id, resource.package_name]),
      ),
    [resources],
  );
  const classificationOptions = useMemo(
    () =>
      resourceClassificationPipelineOptions(
        pipelineCatalog,
        indexScheme?.classification_definitions,
      ),
    [indexScheme, pipelineCatalog],
  );
  const classificationOptionLabels = useMemo(
    () =>
      new Map(
        classificationOptions.map((option) => [
          option.classificationId,
          option.label,
        ]),
      ),
    [classificationOptions],
  );
  const missingResourceCount = useMemo(
    () => resources.filter(resourceManagerCanRemoveMissing).length,
    [resources],
  );
  const selectedResources = useMemo(
    () =>
      resources.filter((resource) => selectedEntryIds.has(resource.entry_id)),
    [resources, selectedEntryIds],
  );
  const selectedMissingCount = useMemo(
    () => selectedResources.filter(resourceManagerCanRemoveMissing).length,
    [selectedResources],
  );
  const actionMissingCount =
    selectedEntryIds.size > 0 ? selectedMissingCount : missingResourceCount;
  const detailReviewUnit =
    detailTarget?.reviewUnitId === undefined ||
    detailTarget.reviewUnitId === null
      ? null
      : ((reviewQueue?.units.find(
          (unit) =>
            unit.kind === "fact" && unit.unit_id === detailTarget.reviewUnitId,
        ) as ResourceIndexReviewFactUnitView | undefined) ?? null);
  const detailResource =
    detailReviewUnit === null
      ? detailResourceForResources(resources, detailTarget)
      : resourceIndexReviewFactResource(
          detailReviewUnit,
          resources.find(
            (resource) => resource.entry_id === detailReviewUnit.entry_id,
          ),
        );
  const detailContentItem = contentIndex && !detailTarget?.original && detailResource
    ? contentPackages.find(({ entryId }) => entryId === detailResource.entry_id)?.items
      .find(({ target }) => target.item_id === detailTarget?.itemId)
    : undefined;
  const activeIndexActivity =
    indexActivity.result?.activities.find(resourceIndexActivityIsLive) ?? null;
  const hasLiveIndexActivity = activeIndexActivity !== null;
  const pendingReviewUnits = reviewQueue?.units ?? [];
  const pendingStage1DirectReviews = reviewQueue?.stage1_direct_reviews ?? [];
  const pendingStage1StructureReviews =
    reviewQueue?.stage1_direct_structure_reviews ?? [];
  const pendingInvalidReviewEntries = reviewQueue?.invalid_entries ?? [];
  const reviewQueueAvailable =
    reviewQueue !== null && reviewQueueError === null;

  useEffect(() => {
    onReviewDirtyChange?.(stage1ReviewDraftDirty || contentReviewDirty);
  }, [onReviewDirtyChange, stage1ReviewDraftDirty, contentReviewDirty]);

  useEffect(
    () => () => {
      onReviewDirtyChange?.(false);
    },
    [onReviewDirtyChange],
  );

  useEffect(() => {
    if (!stage1ReviewDraftDirty || reviewQueue === null) return;
    const stored = writeStage1ReviewRecovery(ownerId, workspaceId, {
      schema_version: 1,
      queue_fence: stage1ReviewQueueFence(reviewQueue),
      direct_queue_fence: stage1DirectReviewQueueFence(reviewQueue),
      fact_direct_dirty: stage1FactDirectDraftDirtyRef.current,
      saved_at_unix_ms: Date.now(),
      review_draft: [...reviewDraft],
      structure_actions: [],
      denied_unit_ids: [],
      direct_draft: [...stage1DirectReviewDraft],
      direct_structure_draft: [...stage1StructureReviewDraft],
    });
    stage1ReviewRecoveryAvailableRef.current = stored;
    if (!stored) {
      setError(
        "第一阶段审核草稿无法写入本机恢复区；当前页面仍保留修改，离开前请先保存审核结果",
      );
    }
  }, [
    ownerId,
    reviewDraft,
    reviewQueue,
    stage1DirectReviewDraft,
    stage1ReviewDraftDirty,
    stage1StructureReviewDraft,
    workspaceId,
  ]);

  useEffect(() => {
    if (!stage1ReviewDraftDirty || typeof window === "undefined") return;
    const preventUnsafeClose = (event: BeforeUnloadEvent) => {
      event.preventDefault();
      event.returnValue = "";
    };
    window.addEventListener("beforeunload", preventUnsafeClose);
    return () => window.removeEventListener("beforeunload", preventUnsafeClose);
  }, [stage1ReviewDraftDirty]);

  useEffect(() => {
    if (
      !stage1ReviewDraftDirty ||
      reviewQueue === null ||
      busy !== null ||
      typeof window === "undefined"
    ) {
      return;
    }
    const draftChangeVersion = stage1ReviewDraftChangeVersionRef.current;
    const serverDraftAlreadySaved =
      stage1ReviewAutoSaveServerVersionRef.current === draftChangeVersion;
    const unitDecisions = serverDraftAlreadySaved
      ? []
      : resourceIndexReviewDraftSaveDecisions(pendingReviewUnits, reviewDraft);
    const localFactDirectDraftDirty = stage1FactDirectDraftDirtyRef.current;
    const serverDirectDraftDecisions: ResourceStage1ReviewUnitSaveDecisionView[] =
      [];
    const attemptKey = JSON.stringify({
      queue: stage1ReviewQueueFence(reviewQueue),
      units: unitDecisions,
      localFactDirectDraftDirty,
      localFactDirectDraft: localFactDirectDraftDirty
        ? [...stage1DirectReviewDraft]
        : [],
      serverDirectDraft: serverDirectDraftDecisions,
      version: draftChangeVersion,
    });
    if (stage1ReviewAutoSaveAttemptRef.current === attemptKey) return;
    const timer = window.setTimeout(() => {
      stage1ReviewAutoSaveAttemptRef.current = attemptKey;
      const changeVersion = draftChangeVersion;
      if (
        unitDecisions.length === 0 &&
        serverDirectDraftDecisions.length === 0
      ) {
        if (stage1ReviewDraftChangeVersionRef.current === changeVersion) {
          stage1ReviewAutoSaveServerVersionRef.current = changeVersion;
          const recoveryAvailable =
            stage1ReviewRecoveryAvailableRef.current === true;
          setNotice(
            recoveryAvailable
              ? localFactDirectDraftDirty
                ? "第一阶段事实审核草稿已保留在本机恢复区；点击“保存审核结果”后提交"
                : "未完成的第一阶段审核草稿已保留在本机恢复区"
              : "审核草稿仅保留在当前页面；本机恢复区写入失败，离开前请先保存审核结果",
          );
        }
        return;
      }
      void runtime
        .saveIndexReviewDraft({
          units: unitDecisions,
          stage1_direct_decisions: serverDirectDraftDecisions,
        })
        .then((savedQueue) => {
          if (stage1ReviewDraftChangeVersionRef.current !== changeVersion)
            return;
          stage1ReviewAutoSaveServerVersionRef.current = changeVersion;
          setReviewQueue((current) =>
            current === reviewQueue ? savedQueue : current,
          );
          const recoveryAvailable =
            stage1ReviewRecoveryAvailableRef.current === true;
          setNotice(
            recoveryAvailable
              ? localFactDirectDraftDirty
                ? "可服务端保存的审核草稿已自动保存；第一阶段事实审核草稿仍保留在本机恢复区，点击“保存审核结果”后提交"
                : "可服务端保存的审核草稿已自动保存；当前编辑仍保留在本机恢复区，点击“保存审核结果”后提交"
              : "可服务端保存的审核草稿已自动保存；其余编辑仅保留在当前页面，离开前请先保存审核结果",
          );
          if (recoveryAvailable) setError(null);
        })
        .catch((saveError: unknown) => {
          if (stage1ReviewDraftChangeVersionRef.current !== changeVersion)
            return;
          const preservation =
            stage1ReviewRecoveryAvailableRef.current === true
              ? "本机恢复区中的草稿已保留"
              : "草稿仅保留在当前页面，离开前请重试或手动保存";
          setError(
            saveError instanceof DesktopRuntimeError
              ? `第一阶段审核草稿自动保存失败（${saveError.code}）；${preservation}`
              : `第一阶段审核草稿自动保存失败；${preservation}`,
          );
        });
    }, STAGE1_REVIEW_AUTOSAVE_MS);
    return () => window.clearTimeout(timer);
  }, [
    busy,
    pendingReviewUnits,
    reviewDraft,
    reviewQueue,
    runtime,
    stage1DirectReviewDraft,
    stage1ReviewDraftDirty,
  ]);

  function markReviewDraftChanged() {
    reviewMutationEpochRef.current += 1;
    stage1ReviewDraftChangeVersionRef.current += 1;
    setStage1ReviewDirty(true);
  }

  function updateStage1DirectReviewDraft(
    projection: ResourceStage1ReviewProjectionView,
    unit: ResourceStage1ReviewUnitWithBinding,
    update: (
      current: ResourceStage1DirectUnitDraft,
    ) => ResourceStage1DirectUnitDraft,
  ) {
    stage1FactDirectDraftDirtyRef.current = true;
    markReviewDraftChanged();
    setStage1DirectReviewDraft((current) => {
      const key = resourceStage1DirectDraftKey(projection, unit);
      const seeded =
        resourceStage1DirectDraftFromReviews([
          { ...projection, units: [unit] },
        ]).get(key) ?? null;
      const existing = current.get(key) ?? seeded;
      if (existing === null) return current;
      const next = new Map(current);
      next.set(key, update(existing));
      return next;
    });
  }

  function updateReviewDraftItem(
    unitId: string,
    entryId: string,
    itemId: string | null,
    update: (current: ResourceReviewDraftItem) => ResourceReviewDraftItem,
  ) {
    markReviewDraftChanged();
    setReviewDraft((current) => {
      const next = new Map(current);
      const key = resourceReviewDraftKey(entryId, itemId, unitId);
      const existing =
        current.get(key) ??
        ({
          unitId,
          entryId,
          itemId,
          fieldDrafts: {},
          classificationTouched: false,
          classificationId: null,
          indexingNoteTouched: false,
          indexingNote: "",
        } satisfies ResourceReviewDraftItem);
      next.set(key, update(existing));
      return next;
    });
  }

  function updateReviewClassificationDraft(
    unitId: string,
    entryId: string,
    itemId: string,
    classificationId: string | null,
  ) {
    updateReviewDraftItem(unitId, entryId, itemId, (current) => ({
      ...current,
      classificationTouched: true,
      classificationId,
    }));
  }

  function updateReviewFieldDraft(
    unitId: string,
    entryId: string,
    itemId: string | null,
    fieldId: string,
    fieldDraft: ResourceReviewFieldDraft,
  ) {
    updateReviewDraftItem(unitId, entryId, itemId, (current) => ({
      ...current,
      fieldDrafts: {
        ...current.fieldDrafts,
        [fieldId]: fieldDraft,
      },
    }));
  }

  async function quarantineInvalidStage1Review(
    entry: ResourceReviewInvalidEntry,
  ) {
    if (resourceReviewQuarantineBlockedReason(entry) !== null) {
      setError("发布状态尚未确定，禁止隔离；请先完成对账");
      return;
    }
    if (
      !window.confirm(
        "此操作只会从活动审核队列移除这条异常记录，不会发布索引。最小诊断事件会保留。确认继续？",
      )
    ) {
      return;
    }
    const sequence = beginAction("review_quarantine");
    if (sequence === null) return;
    setError(null);
    setNotice(null);
    try {
      const quarantineRequest = {
        source: entry.source,
        invalid_id: entry.invalid_id,
        record_label: entry.record_label,
        expected_revision: entry.expected_revision,
        record_fingerprint_sha256: entry.record_fingerprint_sha256,
      } as Parameters<
        ResourceManagerRuntimePort["quarantineResourceReview"]
      >[0] & { record_label: string | null };
      await runtime.quarantineResourceReview(quarantineRequest);
      const refreshed = await runtime.loadIndexReview({});
      if (requestSequence.current !== sequence) return;
      // Quarantining an unrelated corrupt row must not erase unsaved edits on
      // healthy review units. Only replace the server queue snapshot here.
      setReviewQueue(refreshed);
      setReviewQueueError(null);
      setNotice("系统诊断记录已从活动队列隔离，诊断事件已保留");
    } catch (quarantineError) {
      if (requestSequence.current !== sequence) return;
      setError(
        quarantineError instanceof DesktopRuntimeError
          ? `系统诊断记录隔离失败（${quarantineError.code}）`
          : "系统诊断记录隔离失败",
      );
    } finally {
      finishAction(sequence);
    }
  }

  async function rejectStage1PackageCandidates(entryId: string) {
    const sequence = beginAction("candidate_reject");
    if (sequence === null) return;
    reviewMutationEpochRef.current += 1;
    try {
      const result = await runtime.rejectStage1Candidates({
        entry_id: entryId,
      });
      if (requestSequence.current !== sequence) return;
      const refreshed = await runtime.loadIndexReview({});
      if (requestSequence.current !== sequence) return;
      applyReviewQueueMutation(refreshed);
      setNotice(
        result.rejected
          ? `已否决该资源包本轮候选，清除 ${result.discarded_candidate_count} 条临时记录`
          : "该资源包当前没有需要清除的第一阶段候选",
      );
    } catch (rejectError) {
      if (requestSequence.current === sequence) {
        setError(
          rejectError instanceof DesktopRuntimeError
            ? `资源包候选否决失败（${rejectError.code}）`
            : "资源包候选否决失败",
        );
      }
    } finally {
      finishAction(sequence);
    }
  }

  const handleViewResource = useCallback((target: ResourceDetailTarget) => {
    detailTargetRef.current = target;
    setDetailTarget(target);
  }, []);

  function confirmReviewNavigation(): boolean {
    if (contentReviewDirty && !window.confirm("当前审查有未保存的修改，确认离开？")) return false;
    return (
      reviewStage !== "facts" ||
      !reviewDraftDirtyRef.current ||
      window.confirm(
        "当前审核草稿尚未同步到服务端，离开可能丢失未保存内容。确认离开当前审核页吗？",
      )
    );
  }

  function changeReviewStage(nextStage: ResourceIndexReviewStage): void {
    if (nextStage === reviewStage || confirmReviewNavigation()) {
      setReviewStage(nextStage);
    }
  }

  function leaveReviewPage(): void {
    if (!confirmReviewNavigation()) return;
    setPage("table");
    onRequestedPageChange("table");
  }

  async function submitPendingReviewQueue() {
    const sequence = beginAction("review_save");
    if (sequence === null) return;
    reviewMutationEpochRef.current += 1;
    let submitPhase: "draft" | "publish" | "reload" = "draft";
    let submittedUnits: ResourceIndexReviewUnitIdentity[] = [];
    const factDirectDraftSnapshot = new Map(stage1DirectReviewDraft);
    const factDirectDraftWasDirty = stage1FactDirectDraftDirtyRef.current;
    let factDirectDraftEntriesToRestore: Array<
      readonly [string, ResourceStage1DirectUnitDraft]
    > = [];
    let submittedFactDirectBindings = new Set<string>();
    const restoreFactDirectDraft = (
      refreshed: ResourceIndexReviewLoadResultView,
      entries: ReadonlyArray<readonly [string, ResourceStage1DirectUnitDraft]>,
    ): boolean => {
      if (entries.length === 0) return false;
      const reviews = refreshed.stage1_direct_reviews ?? [];
      const activeKeys = new Set(
        reviews.flatMap((projection) =>
          projection.units.map((unit) =>
            resourceStage1DirectDraftKey(projection, unit),
          ),
        ),
      );
      if (!entries.some(([key]) => activeKeys.has(key))) return false;
      setStage1DirectReviewDraft(
        resourceStage1DirectDraftFromRecovery(reviews, entries),
      );
      stage1FactDirectDraftDirtyRef.current = true;
      setStage1ReviewDirty(true);
      return true;
    };
    try {
      let saveQueue =
        reviewQueue ?? ({ review_required: true, units: [] } as const);
      let saveDraft = reviewDraft;
      const draftDecisions = resourceIndexReviewDraftSaveDecisions(
        pendingReviewUnits,
        reviewDraft,
      );
      const draftWasSaved = draftDecisions.length > 0;
      if (draftWasSaved) {
        submittedUnits = [...draftDecisions];
        saveQueue = await runtime.saveIndexReviewDraft({
          units: draftDecisions,
          stage1_direct_decisions: [],
        });
        if (requestSequence.current !== sequence) return;
        saveDraft = resourceIndexReviewDraftFromUnits(saveQueue.units);
        applyReviewQueueMutation(saveQueue);
        setStage1DirectReviewDraft(factDirectDraftSnapshot);
        stage1FactDirectDraftDirtyRef.current = factDirectDraftWasDirty;
        if (factDirectDraftWasDirty) setStage1ReviewDirty(true);
      }
      const decisions = resourceIndexReviewSaveDecisions(
        saveQueue.units,
        saveDraft,
      );
      const factDirectDecisions = resourceStage1DirectSaveDecisions(
        pendingStage1DirectReviews,
        factDirectDraftSnapshot,
      ).filter((decision) =>
        pendingStage1DirectReviews.some((projection) =>
          projection.units.some(
            (unit) =>
              unit.fact.target.target_kind === "item" &&
              unit.review_binding?.unit_id === decision.unit_id,
          ),
        ),
      );
      submittedFactDirectBindings = new Set(
        factDirectDecisions.map((decision) =>
          JSON.stringify([decision.entry_id, decision.unit_id]),
        ),
      );
      const directDecisions = [...factDirectDecisions];
      directDecisions.sort((left, right) =>
        left.entry_id === right.entry_id
          ? left.unit_id.localeCompare(right.unit_id)
          : left.entry_id.localeCompare(right.entry_id),
      );
      if (decisions.length === 0 && directDecisions.length === 0) {
        setError(
          draftWasSaved
            ? "人工草稿已保存；当前仅剩尚未填写完整的红色条目，请继续补全"
            : "当前仅剩尚未填写完整的红色条目；请先补全必填内容",
        );
        return;
      }
      submitPhase = "publish";
      const saveRequest = {
        units: decisions,
        stage1_direct_decisions: directDecisions,
      };
      submittedUnits = [...decisions, ...directDecisions];
      const result = await runtime.saveIndexReview(saveRequest);
      if (requestSequence.current !== sequence) return;
      const directOutcomes =
        (
          result as typeof result & {
            stage1_direct_outcomes?: typeof result.outcomes;
          }
        ).stage1_direct_outcomes ?? [];
      const failedDirectBindings = new Set(
        directOutcomes
          .filter(
            (outcome) =>
              outcome.status === "conflict" || outcome.status === "failed",
          )
          .map((outcome) =>
            JSON.stringify([outcome.entry_id, outcome.unit_id]),
          ),
      );
      factDirectDraftEntriesToRestore = factDirectDraftWasDirty
        ? pendingStage1DirectReviews.flatMap((projection) =>
            projection.units.flatMap((unit) => {
              const binding = unit.review_binding;
              const bindingKey =
                binding === null || binding === undefined
                  ? null
                  : JSON.stringify([binding.entry_id, binding.unit_id]);
              if (
                bindingKey !== null &&
                submittedFactDirectBindings.has(bindingKey) &&
                !failedDirectBindings.has(bindingKey)
              ) {
                return [];
              }
              const key = resourceStage1DirectDraftKey(projection, unit);
              const draft = factDirectDraftSnapshot.get(key);
              return draft === undefined
                ? []
                : ([[key, draft]] as Array<
                    readonly [string, ResourceStage1DirectUnitDraft]
                  >);
            }),
          )
        : [];
      const allOutcomes = [...result.outcomes, ...directOutcomes];
      const successfulUnitIds = new Set(
        allOutcomes
          .filter(
            (outcome) =>
              outcome.status === "published" ||
              outcome.status === "transitioned" ||
              outcome.status === "discarded",
          )
          .map((outcome) => outcome.unit_id),
      );
      const publishedCount = allOutcomes.filter(
        (outcome) => outcome.status === "published",
      ).length;
      const transitionedCount = allOutcomes.filter(
        (outcome) => outcome.status === "transitioned",
      ).length;
      const discardedCount = allOutcomes.filter(
        (outcome) => outcome.status === "discarded",
      ).length;
      reviewMutationEpochRef.current += 1;
      stage1FactDirectDraftDirtyRef.current =
        factDirectDraftEntriesToRestore.length > 0;
      setStage1ReviewDirty(factDirectDraftEntriesToRestore.length > 0);
      setReviewQueue((current) =>
        current === null
          ? current
          : {
              ...current,
              review_required:
                current.units.some(
                  (unit) => !successfulUnitIds.has(unit.unit_id),
                ) ||
                (current.stage1_direct_reviews?.some((projection) =>
                  projection.units.some(
                    (unit) =>
                      unit.review_binding === null ||
                      unit.review_binding === undefined ||
                      !successfulUnitIds.has(unit.review_binding.unit_id),
                  ),
                ) ??
                  false) ||
                (current.stage1_direct_structure_reviews?.some(
                  (projection) =>
                    !successfulUnitIds.has(projection.review_binding.unit_id),
                ) ??
                  false),
              units: current.units.filter(
                (unit) => !successfulUnitIds.has(unit.unit_id),
              ),
            },
      );
      if (
        detailTarget?.reviewUnitId !== undefined &&
        detailTarget.reviewUnitId !== null &&
        successfulUnitIds.has(detailTarget.reviewUnitId)
      ) {
        detailTargetRef.current = null;
        setDetailTarget(null);
      }
      const heldCount = allOutcomes.length - successfulUnitIds.size;
      setNotice(
        successfulUnitIds.size === 0
          ? null
          : [
              publishedCount === 0
                ? null
                : `已保存 ${publishedCount} 个完整审核单元`,
              transitionedCount === 0
                ? null
                : `${transitionedCount} 个结构单元已重建并返回待填写`,
              discardedCount === 0
                ? null
                : `已丢弃 ${discardedCount} 个黄色审核单元，未写入资源索引`,
              heldCount === 0 ? null : `${heldCount} 个单元继续留在审查表`,
            ]
              .filter((part): part is string => part !== null)
              .join("；"),
      );
      setError(
        heldCount === 0
          ? null
          : "未发布的审核单元仍保留；请根据状态提示继续修改",
      );
      if (successfulUnitIds.size > 0) {
        void loadCatalog(true).catch(() => undefined);
      }
      submitPhase = "reload";
      try {
        const refreshed = await runtime.loadIndexReview({});
        if (requestSequence.current !== sequence) return;
        const readbackSummary = resourceIndexReviewReadbackSummary(
          submittedUnits,
          refreshed,
        );
        const readbackPresentation =
          resourceIndexReviewPublishReadbackPresentation(readbackSummary, {
            publishedCount,
            transitionedCount,
            discardedCount,
          });
        applyReviewQueueMutation(refreshed);
        const restoredLocalFactDirect = restoreFactDirectDraft(
          refreshed,
          factDirectDraftEntriesToRestore,
        );
        if (!refreshed.review_required && !restoredLocalFactDirect) {
          clearStage1ReviewRecovery(ownerId, workspaceId);
        }
        setNotice(
          restoredLocalFactDirect
            ? "部分第一阶段事实审核未被服务端接受；原始草稿仍保留在当前页面，请核对后重新提交"
            : readbackPresentation.notice,
        );
        setError(
          restoredLocalFactDirect
            ? `${factDirectDraftEntriesToRestore.length} 个第一阶段事实审核单元发生冲突或失败，未确认内容没有被清除`
            : readbackPresentation.error,
        );
      } catch (reloadError) {
        if (requestSequence.current !== sequence) return;
        const diagnostic =
          reloadError instanceof DesktopRuntimeError
            ? `（${reloadError.code}${reloadError.traceId.trim() === "" ? "" : `；追踪 ${reloadError.traceId}`}）`
            : "";
        setReviewQueueError(
          `审核结果已经保存，但审查表重新加载失败${diagnostic}；请刷新后核对`,
        );
        return;
      }
    } catch (submitError) {
      if (requestSequence.current === sequence) {
        const diagnostic =
          submitError instanceof DesktopRuntimeError
            ? `（${submitError.code}${submitError.traceId.trim() === "" ? "" : `；追踪 ${submitError.traceId}`}）`
            : "";
        const shouldReadBack =
          submitPhase === "publish" ||
          (submitError instanceof DesktopRuntimeError &&
            submitError.code === "resource.manager_review_conflict");
        if (shouldReadBack) {
          try {
            const refreshed = await runtime.loadIndexReview({});
            if (requestSequence.current !== sequence) return;
            const summary = resourceIndexReviewReadbackSummary(
              submittedUnits,
              refreshed,
            );
            const reviewConflict =
              submitError instanceof DesktopRuntimeError &&
              submitError.code === "resource.manager_review_conflict";
            let restoredLocalFactDirect = false;
            if (reviewConflict) {
              // Rebase the preserved local draft onto the fresh server fence.
              setReviewQueue(refreshed);
              setReviewQueueError(null);
              if (factDirectDraftWasDirty) {
                stage1FactDirectDraftDirtyRef.current = true;
                setStage1ReviewDirty(true);
                restoredLocalFactDirect = true;
              }
            } else {
              applyReviewQueueMutation(refreshed);
              restoredLocalFactDirect = factDirectDraftWasDirty
                ? restoreFactDirectDraft(refreshed, [
                    ...factDirectDraftSnapshot,
                  ])
                : false;
            }
            const presentation = resourceIndexReviewFailureReadbackPresentation(
              summary,
              {
                reviewConflict,
                diagnostic,
              },
            );
            setNotice(
              reviewConflict || restoredLocalFactDirect
                ? "服务端审核队列已变化；当前页面中的原始事实审核草稿未被覆盖，请核对后重新提交"
                : presentation.notice,
            );
            setError(
              reviewConflict || restoredLocalFactDirect
                ? `人工审查草稿保存冲突${diagnostic}；未确认的事实审核草稿仍保留在当前页面`
                : presentation.error,
            );
            return;
          } catch (readbackError) {
            if (requestSequence.current !== sequence) return;
            const readbackDiagnostic =
              readbackError instanceof DesktopRuntimeError
                ? `（${readbackError.code}${readbackError.traceId.trim() === "" ? "" : `；追踪 ${readbackError.traceId}`}）`
                : "";
            setReviewQueueError(
              `审核提交状态回读失败${readbackDiagnostic}；恢复前不会建立新任务`,
            );
          }
        }
        setError(
          submitError instanceof DesktopRuntimeError &&
            submitError.code === "resource.manager_review_pending"
            ? `审核单元仍有必填内容未完成${diagnostic}`
            : submitPhase === "draft"
              ? `人工审查草稿保存失败${diagnostic}；未继续发布或丢弃`
              : `审核结果提交失败${diagnostic}；未确认的单元仍保留`,
        );
      }
    } finally {
      finishAction(sequence);
    }
  }

  if (page === "settings" && contentIndex?.settings) {
    const template = indexScheme?.stage1_direct_prompt_catalog.templates.find(({ prompt_id }) => prompt_id === "stage1.boundary");
    return <ResourceContentIndexSettings port={contentIndex} busy={busy !== null} error={error} notice={notice}
      structurePreference={template && { revision: template.version, text: template.task_template }}
      disabledReason={indexingUnavailableReason} onDirtyChange={onSettingsDirtyChange}
      validateStructure={({ revision, text }) => stage1DirectPromptEditIsValid({
        prompt_id: "stage1.boundary", expected_version: revision, task_template: text,
      })}
      onSaveStructure={({ revision, text }) => void saveStructurePrompt({
        prompt_id: "stage1.boundary", expected_version: revision, task_template: text,
      })}
      onBack={() => { setPage("table"); onRequestedPageChange("table"); }} />;
  }

  if (page === "settings" || page === "pipeline") {
    return (
      <ResourceIndexSettingsWorkspace
        activePage={page}
        settingsPage={
          <ResourceStructureSettingsPage
            busy={busy !== null}
            error={error}
            notice={notice}
            pipelineCatalogError={pipelineCatalogError}
            template={indexScheme?.stage1_direct_prompt_catalog.templates.find(
              (candidate) => candidate.prompt_id === "stage1.boundary",
            )}
            onBack={() => {
              setPage("table");
              onRequestedPageChange("table");
            }}
            onOpenPipelines={() => void openPipelines()}
            onSave={(edit) => void saveStructurePrompt(edit)}
          />
        }
        pipelinePage={
          pipelineCatalog === null ? null : (
            <div className="resource-manager__pipeline-page">
              <ResourcePipelineView
                catalog={pipelineCatalog}
                classifications={indexScheme?.classification_definitions ?? []}
                readOnly
                onBack={() => setPage("settings")}
              />
            </div>
          )
        }
      />
    );
  }

  function openStage1Structure(
    target: string | ResourceStage1StructureReviewProjectionView,
  ): void {
    if (typeof target === "string") {
      const activeReviews = pendingStage1StructureReviews.filter(
        (projection) => projection.review_binding.entry_id === target,
      );
      if (activeReviews.length > 1) {
        setError("同一资源包存在多个结构确认任务，已停止修改，请刷新任务状态");
        return;
      }
      const activeReview = activeReviews[0];
      if (activeReview === undefined) {
        setStage1StructureContinuation(null);
        setStage1StructureEntryId(target);
        return;
      }
      target = activeReview;
    }
    setStage1StructureContinuation({
      session_id: target.session_id,
      generation: target.generation,
      source_draft_revision: target.source_draft_revision,
      source_fence_sha256: target.source_fence_sha256,
      review_binding: target.review_binding,
    });
    setStage1StructureEntryId(target.review_binding.entry_id);
  }

  function openManualStage1Structure(entryId: string): void {
    if (indexingUnavailableReason !== undefined) return;
    setStage1StructureContinuation(null);
    setStage1StructureEntryId(entryId);
  }

  function closeStage1Structure(): void {
    setStage1StructureEntryId(null);
    setStage1StructureContinuation(null);
  }

  function handleStage1StructureSaved(
    result: ResourceManagerStage1StructureReplaceResult,
  ): void {
    catalogMutationEpochRef.current += 1;
    reviewMutationEpochRef.current += 1;
    const current = applyCatalog(
      {
        scope: result.catalog.scope,
        resources: result.catalog.resources,
        refreshedAtUnixMs: result.catalog.loaded_at_unix_ms,
        databasePublishedAtUnixMs: result.catalog.database_published_at_unix_ms,
        credentialReadPending: result.catalog.credential_read_pending === true,
      },
      true,
    );
    setError(null);
    const resource = current.resources.find((entry) => entry.entry_id === result.entry_id);
    setNotice(resource === undefined
      ? "已收到保存回执，但该资源包已不在当前目录"
      : resourceManagerStage1StructureSavedNotice({
          ...result,
          resource_item_count: resource.items.length,
        }));
    void loadCatalog(true).catch(() =>
      setCatalogSyncWarning(
        "资源结构已保存，但资源列表刷新失败；正式结构不受影响，请稍后刷新",
      ),
    );
  }

  if (page === "review") {
    if (contentIndex && !showLegacyReview) return (
      <ResourceContentReviewTable
        items={contentPackages.flatMap((resource) => resource.items)}
        state={contentState}
        onBack={leaveReviewPage}
        onHistory={() => {
          if (!confirmReviewNavigation()) return;
          setShowLegacyReview(true);
          void readHistoricalReview();
        }}
        getItemLocalFacts={getItemLocalFacts}
        onDirtyChange={setContentReviewDirty}
        writesDisabledReason={indexingUnavailableReason}
      />
    );
    return (
      <>
        {contentIndex ? <div className="resource-content resource-content--history">
          <button type="button" onClick={() => setShowLegacyReview(false)}>返回本次资源审查</button>
        </div> : null}
        <ResourceIndexReviewPage
          stage={reviewStage}
          unifiedReviewPage={
            reviewStage === "facts" ? null : (
              <>
                <p className="resource-manager__workflow-status">
                  {RESOURCE_INFORMATION_INDEX_DISABLED_REASON}
                </p>
                <ResourceStage2ReviewSheetController
                  key={reviewStage}
                  runtime={runtime}
                  readOnly
                />
              </>
            )
          }
          units={reviewQueueAvailable ? pendingReviewUnits : []}
          directReviews={reviewQueueAvailable ? pendingStage1DirectReviews : []}
          structureReviews={
            reviewQueueAvailable ? pendingStage1StructureReviews : []
          }
          invalidEntries={
            reviewQueueAvailable ? pendingInvalidReviewEntries : []
          }
          resourcePackageNamesByEntryId={reviewPackageNamesByEntryId}
          queueAvailable={reviewQueueAvailable}
          draft={reviewDraft}
          directDraft={stage1DirectReviewDraft}
          busy={busy !== null || hasLiveIndexActivity}
          error={error ?? reviewQueueError}
          notice={notice}
          readOnly
          rerunDisabledReason={RESOURCE_FACT_INDEX_DISABLED_REASON}
          onStageChange={changeReviewStage}
          onBack={leaveReviewPage}
          onView={(unitId, entryId, itemId) => {
            const target = { entryId, itemId, reviewUnitId: unitId };
            detailTargetRef.current = target;
            setDetailTarget(target);
          }}
          onClassificationDraftChange={(unit, itemId, classificationId) =>
            updateReviewClassificationDraft(
              unit.unit_id,
              unit.entry_id,
              itemId,
              classificationId,
            )
          }
          onFieldDraftChange={(unit, itemId, fieldId, fieldDraft) =>
            updateReviewFieldDraft(
              unit.unit_id,
              unit.entry_id,
              itemId,
              fieldId,
              fieldDraft,
            )
          }
          onDirectDraftChange={updateStage1DirectReviewDraft}
          onQuarantineInvalid={(entry) =>
            void quarantineInvalidStage1Review(entry)
          }
          onRejectPackageCandidates={(entryId) =>
            rejectStage1PackageCandidates(entryId)
          }
          onOpenStructure={openStage1Structure}
          onSubmitDraft={() => void submitPendingReviewQueue()}
        />
        {stage1StructureEntryId === null ? null : (
          <ResourceStage1StructureDialog
            entryId={stage1StructureEntryId}
            runtime={runtime}
            continuation={stage1StructureContinuation}
            readOnly
            suggestedPaths={resourceManagerStage1StructureProposalPaths(
              pendingStage1StructureReviews,
              stage1StructureEntryId,
            )}
            onClose={closeStage1Structure}
            onSaved={handleStage1StructureSaved}
          />
        )}
        {detailResource === null ? null : (
          <ResourceDetailDialog
            key={`${detailTarget?.reviewUnitId ?? detailResource.entry_id}:${detailTarget?.itemId ?? "package"}`}
            resource={detailResource}
            itemId={detailTarget?.itemId ?? null}
            workspaceId={workspaceId?.trim() || null}
            runtime={runtime}
            factFieldDefinitions={
              (detailReviewUnit?.frozen_schema?.field_contracts ??
                []) as readonly ResourceIndexReviewFactFieldContractView[]
            }
            classificationDefinitions={
              detailReviewUnit?.frozen_schema?.classification_options ?? []
            }
            factPatchBusy={busy !== null || hasLiveIndexActivity}
            reviewMode={true}
            reviewReadOnly
            reviewSearchDiagnostics={
              detailReviewUnit?.search_diagnostics ?? null
            }
            reviewDraftItem={
              detailTarget === null
                ? undefined
                : reviewDraft.get(
                    resourceReviewDraftKey(
                      detailTarget.entryId,
                      detailTarget.itemId,
                      detailTarget.reviewUnitId ?? detailTarget.entryId,
                    ),
                  )
            }
            onFactPatch={async () => {
              throw new Error("resource.index_legacy_execution_disabled");
            }}
            onIndexingNoteSubmit={undefined}
            onClose={() => {
              detailTargetRef.current = null;
              setDetailTarget(null);
            }}
          />
        )}
      </>
    );
  }

  const refreshBusy = busy === "refresh" || busy === "automatic";
  const structureOnlyUnavailableReason =
    indexingUnavailableReason ??
    resourceManagerStructureActionUnavailableReason({
      busy: busy !== null,
      catalogLoaded: catalog !== null,
      credentialReadPending: catalog?.credentialReadPending === true,
      indexSchemeLoaded: indexScheme !== null,
    }) ?? (selectedItemKeys.size > 0 ? "结构判断只接受资源包，请取消资源项勾选" : null);
  function structureReindexBlocker(resource: ResourceManagerResourceInfo): string | null {
    const blocked = structureSourceBlocker(resource);
    if (blocked !== null || !contentIndex) return blocked;
    if (!contentState.activityReady || contentState.activityError || Object.hasOwn(contentState.packageErrors, resource.entry_id)) return "信息索引状态未确认";
    const items = contentState.packages[resource.entry_id];
    if (resource.items.some(({ item_id }) => items?.[item_id]?.credential_revision !== resource.credential_revision)) {
      return "信息索引状态未确认";
    }
    if (resource.items.some(({ item_id }) => items?.[item_id]?.candidate != null)) return "已有待审的信息索引";
    if (resource.items.some(({ item_id }) => {
      const task = contentState.tasks[contentIndexTargetKey({ entry_id: resource.entry_id, resource_id: resource.resource_id, item_id })];
      return task !== undefined && !finishedTask(task.phase);
    })) return "已有未结束或未确认的信息索引任务";
    return null;
  }

  function openStructureChoice() {
    if (structureOnlyUnavailableReason !== null || catalog === null) return;
    const selected = new Set(selectedEntryIdsRef.current);
    const indexed = resources.filter((resource) => resource.items.length > 0 &&
      (selected.size === 0 || selected.has(resource.entry_id))).map((resource) => ({
        key: resource.entry_id, name: resource.package_name, blocker: structureReindexBlocker(resource),
      }));
    if (indexed.length > 0) setIndexConfirmation({ kind: "structure", catalog, selected, indexed });
    else if (selected.size === 0) {
      globalStructureCatalog.current = catalog;
      setPendingGlobalAction("structure");
    } else void submitStructureDetermination(false, catalog, selected);
  }

  const informationRows: readonly InformationIndexSelection[] = selectedContentItems.map(({ target, name, packageName }) => {
    const resource = resourcesByEntry.get(target.entry_id);
    const view = contentState.packages[target.entry_id]?.[target.item_id];
    const current = resource?.resource_id === target.resource_id && view?.credential_revision === resource.credential_revision &&
      !Object.hasOwn(contentState.packageErrors, target.entry_id) ? view : undefined;
    const force = current?.published ?? null;
    const blocker = resource === undefined ? "该资源项已不在目录" : structureSourceBlocker(resource) ??
      (force === null ? "该资源项的索引状态暂未确认" : contentState.indexBlocker(target, force));
    return { key: contentIndexTargetKey(target), target, name, packageName, force, blocker,
      credentialRevision: current?.credential_revision ?? null };
  });
  const informationIndexUnavailableReason = indexingUnavailableReason ??
    (!contentState.canStart ? contentState.unavailableReason ?? "当前宿主未接入正式信息索引"
      : catalog === null ? busy === "load" ? "正在读取资源目录" : "资源目录暂不可用"
        : catalog.credentialReadPending ? "正在读取资源凭证"
          : contentState.busy || busy !== null ? "正在处理资源操作"
            : contentState.activityError !== null ? "信息索引任务状态未确认，请先刷新任务状态"
              : !contentState.activityReady ? "正在读取信息索引任务状态"
              : informationRows.length === 0 ? contentPackages.some(({ items }) => items.length > 0)
                ? "请选择要索引的资源项或整个资源包" : "暂无正式资源项"
                : informationRows.every(({ blocker, force }) => blocker !== null && !force)
                  ? informationRows[0]?.blocker ?? "所选资源项暂不可索引" : null);

  function submitInformation(shown: readonly InformationIndexSelection[], reindex: boolean) {
    if (informationIndexUnavailableReason !== null) return;
    const current = new Map(informationRows.map((row) => [row.key, row]));
    if (shown.length !== current.size || shown.some(({ key }) => !current.has(key))) {
      setError("所选资源项已变化，没有提交信息索引；请重新确认");
      return;
    }
    const rows: ContentIndexAttempt[] = [];
    const skipped: string[] = [];
    for (const row of shown) {
      const latest = current.get(row.key);
      if (!latest || latest.force !== row.force || latest.credentialRevision !== row.credentialRevision ||
          latest.target.resource_id !== row.target.resource_id) {
        skipped.push("凭证或索引发生变化");
      } else if (row.blocker || latest.blocker) {
        skipped.push(latest.blocker ?? row.blocker!);
      } else if (row.force && !reindex) {
        skipped.push("跳过已有批准索引的项");
      } else if (row.force !== null) rows.push({ target: row.target, force: row.force });
    }
    if (rows.length > LOCAL_INDEX_SELECTION_LIMIT) {
      setError(`信息索引每次最多接受 ${LOCAL_INDEX_SELECTION_LIMIT} 个资源项；请缩小勾选范围`);
      return;
    }
    setError(null);
    void contentState.startSelection(rows, skipped);
  }

  function openInformationChoice() {
    if (informationIndexUnavailableReason !== null) return;
    if (informationRows.some(({ force }) => force === true)) setIndexConfirmation({ kind: "information", rows: informationRows });
    else submitInformation(informationRows, false);
  }
  const pendingGlobalResourceCount =
    pendingGlobalAction === "remove_missing" ? actionMissingCount : resources.length;
  const structureActivities = indexActivity.result?.activities
    .filter((activity) => activity.execution_route_state === "workbench_managed")
    .sort(
      (left, right) => right.batch.created_at_unix_ms - left.batch.created_at_unix_ms,
    ) ?? [];
  const latestStructureActivities = structureActivities.filter((activity) =>
    activity.batch.created_at_unix_ms === structureActivities[0]?.batch.created_at_unix_ms,
  );
  const displayedStructureActivity = latestStructureActivities.find((activity) =>
    activity.progress.failed_count > 0 || resourceIndexActivityTerminalStatus(activity) === "failed",
  ) ?? latestStructureActivities.find(resourceIndexActivityIsLive) ?? latestStructureActivities[0];

  return (
    <section
      className="system-surface resource-manager"
      aria-labelledby="resource-manager-title"
    >
      <div className="resource-manager__table-page resource-table-page">
      <header className="resource-manager__header">
        <div className="resource-manager__heading">
          <Database size={20} aria-hidden="true" />
          <h1 id="resource-manager-title">资源管理器</h1>
        </div>
        <div className="resource-manager__actions">
          <div className="resource-manager__action-group">
            <span>资源操作</span>
            <button
              type="button"
              className="resource-manager__remove-missing-action"
              disabled={
                busy !== null ||
                catalog?.credentialReadPending === true ||
                actionMissingCount === 0
              }
              title={
                selectedEntryIds.size > 0
                  ? "删除所选范围内已确认缺失的记录，不删除磁盘文件"
                  : "删除全部已确认缺失的记录，不删除磁盘文件"
              }
              onClick={() =>
                selectedEntryIds.size === 0
                  ? setPendingGlobalAction("remove_missing")
                  : setShowRemoveMissingConfirmation(true)
              }
              {...effectAttributes("press_feedback")}
            >
              {busy === "remove_missing" ? (
                <LoaderCircle
                  className="resource-manager__spinner"
                  size={16}
                  aria-hidden="true"
                />
              ) : (
                <Trash2 size={16} aria-hidden="true" />
              )}
              删除缺失项
            </button>
            <button
              type="button"
              disabled={
                busy !== null ||
                catalog === null ||
                catalog.credentialReadPending ||
                resources.length === 0
              }
              title={
                selectedEntryIds.size > 0
                  ? "清理所选资源凭证中已经移除的旧字段"
                  : "清理全部资源凭证中已经移除的旧字段"
              }
              onClick={() => setShowObsoleteCleanupConfirmation(true)}
              {...effectAttributes("press_feedback")}
            >
              {busy === "cleanup_obsolete" ? (
                <LoaderCircle
                  className="resource-manager__spinner"
                  size={16}
                  aria-hidden="true"
                />
              ) : (
                <Eraser size={16} aria-hidden="true" />
              )}
              校准过期
            </button>
            <button
              type="button"
              disabled={busy !== null}
              title="查看教程，确认后打开内置空白资源凭证模板所在文件夹"
              onClick={() => setShowCredentialTutorial(true)}
              {...effectAttributes("press_feedback")}
            >
              {busy === "credential" ? (
                <LoaderCircle
                  className="resource-manager__spinner"
                  size={16}
                  aria-hidden="true"
                />
              ) : (
                <FileKey2 size={16} aria-hidden="true" />
              )}
              获取资源凭证
            </button>
            <button
              type="button"
              disabled={busy !== null}
              title="选择范围内寻找本项目资源凭证并引入资源目录"
              onClick={() => void chooseDirectory("scan")}
              {...effectAttributes("press_feedback")}
            >
              {busy === "scan" ? (
                <LoaderCircle
                  className="resource-manager__spinner"
                  size={16}
                  aria-hidden="true"
                />
              ) : (
                <FolderSearch size={16} aria-hidden="true" />
              )}
              引入新资源
            </button>
          </div>
          <div className="resource-manager__action-group">
            <span>刷新</span>
            <button
              type="button"
              title={
                catalog?.credentialReadPending === true
                  ? "继续读取尚未完成的资源凭证，不对当前局部目录执行刷新"
                  : selectedEntryIds.size > 0
                    ? "刷新所选资源的位置与凭证状态"
                    : "刷新全部已保存资源的位置与凭证状态"
              }
              disabled={busy !== null || catalog === null}
              onClick={() => {
                if (selectedEntryIds.size === 0) {
                  setPendingGlobalAction("refresh");
                } else {
                  void refreshCurrent("manual");
                }
              }}
              {...effectAttributes("press_feedback")}
            >
              {refreshBusy ? (
                <LoaderCircle
                  className="resource-manager__spinner"
                  size={16}
                  aria-hidden="true"
                />
              ) : (
                <RefreshCw size={16} aria-hidden="true" />
              )}
              刷新
            </button>
            <div className="resource-manager__refresh-settings">
              <label className="resource-manager__switch">
                <input
                  type="checkbox"
                  role="switch"
                  aria-label="自动刷新"
                  title="按所选间隔刷新已保存资源的位置与凭证状态，不重新扫描引入范围"
                  aria-checked={autoRefresh}
                  checked={autoRefresh}
                  disabled={catalog === null}
                  onChange={(event) =>
                    setAutoRefresh(event.currentTarget.checked)
                  }
                />
                <span
                  className="resource-manager__switch-track"
                  aria-hidden="true"
                />
                <span>自动刷新</span>
              </label>
              <select
                aria-label="自动刷新间隔"
                title="设置已保存资源的自动刷新间隔"
                value={refreshIntervalSeconds}
                disabled={!autoRefresh || catalog === null}
                onChange={(event) =>
                  setRefreshIntervalSeconds(Number(event.currentTarget.value))
                }
              >
                {RESOURCE_MANAGER_REFRESH_INTERVALS.map((interval) => (
                  <option key={interval.seconds} value={interval.seconds}>
                    {interval.label}
                  </option>
                ))}
              </select>
            </div>
          </div>
        </div>
      </header>
      <section className="resource-manager__workflow" aria-label="索引工作流">
        <header className="resource-manager__workflow-heading">
          <strong>资源索引流程</strong>
        </header>
        <div className="resource-manager__workflow-controls">
          <div className="resource-manager__workflow-step">
            <span className="resource-manager__workflow-step-number">1</span>
            <div className="resource-manager__workflow-action-stack">
              <button
                type="button"
                className="resource-manager__index-action"
                disabled={structureOnlyUnavailableReason !== null}
                title={
                  structureOnlyUnavailableReason ??
                  (selectedEntryIds.size > 0
                    ? "对所选资源包执行结构判断"
                    : "确认后在整个目录执行结构判断")
                }
                onClick={openStructureChoice}
                {...effectAttributes("press_feedback")}
              >
                {busy === "index" ? (
                  <LoaderCircle
                    className="resource-manager__spinner"
                    size={16}
                    aria-hidden="true"
                  />
                ) : (
                  <FolderTree size={16} aria-hidden="true" />
                )}
                结构判断
              </button>
            </div>
          </div>
          <ArrowRight
            className="resource-manager__workflow-arrow"
            size={18}
            aria-hidden="true"
          />
          <div className="resource-manager__workflow-step">
            <span className="resource-manager__workflow-step-number">2</span>
            <div className="resource-manager__workflow-action-stack">
              <button
                type="button"
                className="resource-manager__index-action"
                disabled={informationIndexUnavailableReason !== null}
                aria-describedby={informationIndexUnavailableReason === null ? undefined : informationIndexStatusId}
                title={informationIndexUnavailableReason ?? "对所选资源项提交信息索引"}
                onClick={openInformationChoice}
                {...effectAttributes("press_feedback")}
              >
                <Play size={16} aria-hidden="true" />
                信息索引
              </button>
            </div>
          </div>
        </div>
        {informationIndexUnavailableReason === null ? null : (
          <p id={informationIndexStatusId} className="resource-manager__workflow-status">
            {informationIndexUnavailableReason}
          </p>
        )}
        {indexActivity.error === null && displayedStructureActivity !== undefined ? (
          <p className="resource-manager__workflow-status" role="status">
            {resourceManagerStructureTaskStatus(displayedStructureActivity)}
          </p>
        ) : null}
      </section>
      <div className="resource-manager__summary" aria-live="polite">
        <div className="resource-manager__scope-summary">
          <span>{resources.length} 个资源包</span>
          <span>{selectedEntryIds.size} 个资源包已选择</span>
          <span>{contentIndex ? selectedContentItems.length : selectedItemKeys.size} 个资源项已选择</span>
          <span>{missingResourceCount} 项文件缺失</span>
          {catalog?.credentialReadPending === true ? <span>正在读取资源凭证</span> : null}
          {catalog === null ? null : (
            <span>最近刷新：{formatTime(catalog.refreshedAtUnixMs)}</span>
          )}
        </div>
        {notice === null ? null : <p>{notice}</p>}
        {error === null ? null : <p role="alert">{error}</p>}
        {(activitySyncWarning ?? indexActivity.error) === null ? null : (
          <p role="alert">{activitySyncWarning ?? indexActivity.error}</p>
        )}
        {catalogSyncWarning === null ? null : (
          <p role="alert">{catalogSyncWarning}</p>
        )}
      </div>
      <div className="resource-manager__catalog-content">
        {contentIndex ? <ResourceContentCatalogTable
          packages={contentPackages}
          state={contentState}
          loading={busy === "load"}
          selectedEntries={selectedEntryIds}
          wholePackages={wholePackageEntryIdsRef.current}
          selectedItems={({ target }) => wholePackageEntryIdsRef.current.has(target.entry_id) ||
            selectedItemKeys.has(resourceItemSelectionKey(target.entry_id, target.item_id))}
          onSelectPackage={updateSelection}
          onSelectItem={(target, checked) => updateItemSelection(target.entry_id, target.item_id, checked)}
          onClearSelection={() => updateAllSelection(false)}
          onStructure={indexingUnavailableReason !== undefined || catalog?.credentialReadPending === true
            ? undefined : openManualStage1Structure}
          onView={(entryId, itemId) => handleViewResource({ entryId, itemId })}
          onUseOriginal={({ target }) => void openLocalIndexedResource(contentUse, target.resource_id, target.item_id)}
          onOpenReview={() => { setShowLegacyReview(false); setPage("review"); onRequestedPageChange("review"); }}
          extraPromptPort={indexingUnavailableReason === undefined && catalog?.credentialReadPending === false ? contentIndex : undefined}
        /> : <ResourceManagerResourceTable
          resources={resources}
          loading={busy === "load"}
          runtime={runtime}
          {...(onOpenComponent === undefined ? {} : { onOpenComponent })}
          selectedEntryIds={selectedEntryIds}
          selectedItemKeys={selectedItemKeys}
          wholePackageEntryIds={wholePackageEntryIdsRef.current}
          onAllSelectionChange={updateAllSelection}
          onSelectionChange={updateSelection}
          onItemSelectionChange={updateItemSelection}
          classificationOptionLabels={classificationOptionLabels}
          {...(indexingUnavailableReason !== undefined || catalog?.credentialReadPending === true
            ? {}
            : {
                onClassificationChange: (
                  resource: ResourceManagerResourceInfo,
                  itemId: string,
                  classificationId: string | null,
                ) =>
                  void handleTableClassificationChange(
                    resource,
                    itemId,
                    classificationId,
                  ),
                onOpenStructure: openManualStage1Structure,
              })}
          onView={handleViewResource}
        />}
      </div>
      </div>

      {stage1StructureEntryId === null ? null : (
        <ResourceStage1StructureDialog
          entryId={stage1StructureEntryId}
          runtime={runtime}
          onClose={closeStage1Structure}
          onSaved={handleStage1StructureSaved}
        />
      )}

      {pendingGlobalAction === null ? null : (
        <ResourceGlobalScopeConfirmationDialog
          action={pendingGlobalAction}
          resourceCount={pendingGlobalResourceCount}
          onClose={() => { globalStructureCatalog.current = null; setPendingGlobalAction(null); }}
          onConfirm={() => {
            const action = pendingGlobalAction;
            const shown = globalStructureCatalog.current;
            globalStructureCatalog.current = null;
            setPendingGlobalAction(null);
            if (action === "refresh") {
              void refreshCurrent("manual");
            } else if (action === "structure") {
              if (shown !== null) void submitStructureDetermination(false, shown, new Set());
            } else {
              void removeMissingSelected();
            }
          }}
        />
      )}

      {indexConfirmation === null ? null : <IndexConfirmation kind={indexConfirmation.kind}
        indexed={indexConfirmation.kind === "structure" ? indexConfirmation.indexed : indexConfirmation.rows.filter(({ force }) => force === true)}
        total={indexConfirmation.kind === "structure"
          ? indexConfirmation.selected.size || indexConfirmation.catalog.resources.length : indexConfirmation.rows.length}
        all={indexConfirmation.kind === "structure" && indexConfirmation.selected.size === 0}
        onCancel={() => setIndexConfirmation(null)}
        onChoose={(reindex) => {
          setIndexConfirmation(null);
          if (indexConfirmation.kind === "structure") void submitStructureDetermination(reindex, indexConfirmation.catalog,
            indexConfirmation.selected, new Set(indexConfirmation.indexed.filter(({ blocker }) => blocker === null).map(({ key }) => key)));
          else submitInformation(indexConfirmation.rows, reindex);
        }} />}

      {showRemoveMissingConfirmation ? (
        <ResourceRemoveMissingDialog
          resourceCount={actionMissingCount}
          busy={busy === "remove_missing"}
          onClose={() => setShowRemoveMissingConfirmation(false)}
          onConfirm={() => void removeMissingSelected()}
        />
      ) : null}

      {showObsoleteCleanupConfirmation ? (
        <ResourceObsoleteFieldCleanupDialog
          global={selectedEntryIds.size === 0}
          resourceCount={
            selectedEntryIds.size === 0
              ? resources.length
              : selectedEntryIds.size
          }
          busy={busy === "cleanup_obsolete"}
          onClose={() => setShowObsoleteCleanupConfirmation(false)}
          onConfirm={() => void cleanupObsoleteFields()}
        />
      ) : null}

      {invalidCredentialTarget === null ? null : (
        <ResourceInvalidCredentialDialog
          action={invalidCredentialTarget.action}
          busy={busy === "invalid_credential"}
          onClose={() => setInvalidCredentialTarget(null)}
          onConfirm={() => void resolveInvalidCredential()}
        />
      )}

      {showCredentialTutorial ? (
        <ResourceCredentialTutorialDialog
          busy={busy === "credential"}
          onClose={() => setShowCredentialTutorial(false)}
          onConfirm={() => void acquireCredential()}
        />
      ) : null}

      {detailContentItem !== undefined ? (() => {
        const { target, name, packageName, credentialRevision } = detailContentItem;
        const packageError = contentState.packageErrors[target.entry_id];
        const view = contentState.packages[target.entry_id]?.[target.item_id];
        return <ResourceContentItemDetails key={contentIndexTargetKey(target)} name={name} packageName={packageName}
          facts={getItemLocalFacts(target) ?? []} definition={contentState.definition} definitionError={contentState.definitionError}
          view={!packageError && view?.credential_revision === credentialRevision ? view : undefined} packageError={packageError}
          openSource={(reference) => contentState.open(target, reference)}
          onOriginal={() => handleViewResource({ entryId: target.entry_id, itemId: target.item_id, original: true })}
          onClose={() => { detailTargetRef.current = null; setDetailTarget(null); }} />;
      })() : detailResource === null ? null : (
        <ResourceDetailDialog
          key={`${detailResource.entry_id}:${detailTarget?.itemId ?? "package"}`}
          resource={detailResource}
          itemId={detailTarget?.itemId ?? null}
          onViewItem={contentIndex && detailTarget?.itemId === null ? (itemId) =>
            handleViewResource({ entryId: detailResource.entry_id, itemId }) : undefined}
          workspaceId={workspaceId?.trim() || null}
          runtime={runtime}
          factFieldDefinitions={resourceFactFieldDefinitions(
            indexScheme?.custom_fields ?? [],
          )}
          classificationDefinitions={
            indexScheme?.classification_definitions ?? []
          }
          factPatchBusy={busy === "fact_patch" || busy === "fact_rerun"}
          onInvalidCredentialAction={(action) =>
            setInvalidCredentialTarget({
              entryId: detailResource.entry_id,
              action,
            })
          }
          onFactPatch={(fieldOverrides, classificationOverrides) =>
            applyFactPatch(
              detailResource,
              fieldOverrides,
              classificationOverrides,
            )
          }
          factRerunDisabledReason={RESOURCE_FACT_INDEX_DISABLED_REASON}
          onIndexingNoteSubmit={async (request) => {
            if (
              request.entry_id !== detailResource.entry_id ||
              request.item_id !== detailTarget?.itemId
            ) {
              throw new Error("resource.index_item_instruction_mismatch");
            }
            await applyFactPatch(
              detailResource,
              [],
              [],
              [
                {
                  item_id: request.item_id,
                  indexing_note: request.indexing_note,
                },
              ],
            );
          }}
          onResourceUpdated={(
            nextResource,
            baseCatalogGeneration,
            catalogGeneration,
          ) => {
            const current = catalogRef.current;
            if (current === null) return;
            const decision = resourceCatalogWithLocalProjection(
              current,
              nextResource,
              baseCatalogGeneration,
              catalogGeneration,
            );
            if (decision.action === "apply") {
              applyCatalog(decision.catalog, true);
            } else if (decision.action === "reload") {
              void loadCatalog(true).catch(() => undefined);
            }
          }}
          onClose={() => {
            detailTargetRef.current = null;
            setDetailTarget(null);
          }}
        />
      )}
    </section>
  );
}

function detailResourceForResources(
  resources: readonly ResourceManagerResourceInfo[],
  target: ResourceDetailTarget | null,
): ResourceManagerResourceInfo | null {
  return (
    resources.find((resource) => resource.entry_id === target?.entryId) ?? null
  );
}

function ResourceManagerFeedback({
  error,
  notice,
  activitySyncWarning = null,
  catalogSyncWarning = null,
}: Readonly<{
  error: string | null;
  notice: string | null;
  activitySyncWarning?: string | null;
  catalogSyncWarning?: string | null;
}>) {
  if (
    error === null &&
    notice === null &&
    activitySyncWarning === null &&
    catalogSyncWarning === null
  ) {
    return null;
  }
  return (
    <div className="resource-manager__subpage-feedback" aria-live="polite">
      {error === null ? null : <p role="alert">{error}</p>}
      {error !== null || notice === null ? null : <p>{notice}</p>}
      {activitySyncWarning === null ? null : (
        <p role="alert">{activitySyncWarning}</p>
      )}
      {catalogSyncWarning === null ? null : (
        <p role="alert">{catalogSyncWarning}</p>
      )}
    </div>
  );
}

function ResourceStructureSettingsPage({
  busy,
  error,
  notice,
  pipelineCatalogError,
  template,
  onBack,
  onOpenPipelines,
  onSave,
}: Readonly<{
  busy: boolean;
  error: string | null;
  notice: string | null;
  pipelineCatalogError: string | null;
  template: ResourceStage1DirectPromptTemplateView | undefined;
  onBack: () => void;
  onOpenPipelines: () => void;
  onSave: (edit: ResourceStage1DirectPromptTemplateEditView) => void;
}>) {
  const [localDraft, setLocalDraft] =
    useState<ResourceStage1DirectPromptTemplateEditView | null>(null);
  const draft =
    template === undefined
      ? null
      : localDraft?.expected_version === template.version
        ? localDraft
        : stage1DirectPromptEditForTemplate(template);

  return (
    <section
      className="system-surface resource-index-settings"
      aria-labelledby="resource-index-settings-title"
    >
      <header className="resource-index-subpage__header">
        <button
          type="button"
          title="返回资源管理器"
          aria-label="返回资源管理器"
          onClick={onBack}
          {...effectAttributes("press_feedback")}
        >
          <ArrowLeft size={17} aria-hidden="true" />
        </button>
        <div className="resource-index-review__direct-value">
          <Settings2 size={19} aria-hidden="true" />
          <h1 id="resource-index-settings-title">索引设置</h1>
        </div>
      </header>
      <ResourceManagerFeedback error={error} notice={notice} />
      <div className="resource-index-settings__stage resource-table-page">
        <section
          className="resource-index-settings__direct"
          aria-label="结构判断设置"
        >
          <div className="resource-index-settings__section-heading">
            <strong>结构判断</strong>
            <span>默认主模型由易辰设置的「对话工作台」统一管理，资源管理不单独绑定模型。</span>
          </div>
          {template === undefined || draft === null ? (
            <p>{busy ? "正在读取结构判断提示词" : "结构判断提示词暂不可用"}</p>
          ) : (
            <>
              <ResourceStage1DirectPromptEditor
                template={template}
                draft={draft}
                busy={busy}
                onChange={setLocalDraft}
              />
              <button
                type="button"
                disabled={
                  busy ||
                  !stage1DirectPromptEditIsValid(draft) ||
                  !stage1DirectPromptEditDiffers(template, draft)
                }
                onClick={() => onSave(draft)}
                {...effectAttributes("press_feedback")}
              >
                保存结构判断提示词
              </button>
            </>
          )}
        </section>
        <section
          className="resource-index-settings__direct"
          aria-label="已停用的索引设置"
        >
          <p>{RESOURCE_FACT_INDEX_DISABLED_REASON}</p>
          <p>{RESOURCE_INFORMATION_INDEX_DISABLED_REASON}</p>
          <p>{RESOURCE_KNOWLEDGE_INDEX_DISABLED_REASON}</p>
          {pipelineCatalogError === null ? null : (
            <p role="alert">{pipelineCatalogError}</p>
          )}
          <button
            type="button"
            disabled={busy}
            onClick={onOpenPipelines}
            {...effectAttributes("press_feedback")}
          >
            查看历史分类管道
          </button>
        </section>
      </div>
    </section>
  );
}

export function ResourceIndexSettingsPage({
  stage,
  busy,
  error,
  notice,
  pipelineCatalogError,
  executionBinding,
  executionBindingDraft,
  executionBindingLoading,
  executionBindingError,
  indexScheme,
  directPromptCatalog,
  stage1Workflow,
  stage1FieldContracts = [],
  stage2Settings,
  stage2SettingsError,
  showIndexScheme,
  onStageChange,
  onBack,
  onOpenPipelines,
  onReloadBinding,
  onBindingDraftChange,
  onSaveBinding,
  onSaveStage1DirectPromptEdits,
  onRestoreStage1DirectPrompts,
  onSaveStage1TaskTimeout,
  onOpenIndexScheme,
  onReloadStage2Settings,
  onSaveStage2AdditionalPrompt,
  onSaveStage2TaskPrompt,
  onCloseIndexScheme,
  onSaveIndexScheme,
  knowledgeWorkspace,
}: Readonly<{
  stage: ResourceIndexSettingsStage;
  busy: ResourceManagerAction | null;
  error: string | null;
  notice: string | null;
  pipelineCatalogError: string | null;
  executionBinding: ResourceIndexExecutionBindingLoadResult | null;
  executionBindingDraft: ResourceIndexModelBindingIntent | null;
  executionBindingLoading: boolean;
  executionBindingError: string | null;
  indexScheme: ResourceIndexScheme | null;
  directPromptCatalog: ResourceStage1DirectPromptCatalogView | null;
  stage1Workflow: Stage1WorkflowPresentationView | null;
  stage1FieldContracts?: readonly ResourceIndexPipelineFieldContract[];
  stage2Settings: ResourceStage2SettingsSnapshot | null;
  stage2SettingsError: string | null;
  showIndexScheme: boolean;
  onStageChange: (stage: ResourceIndexSettingsStage) => void;
  onBack: () => void;
  onOpenPipelines: () => void;
  onReloadBinding: () => void;
  onBindingDraftChange: (draft: ResourceIndexModelBindingIntent) => void;
  onSaveBinding: () => void;
  onSaveStage1DirectPromptEdits: (
    edits: readonly ResourceStage1DirectPromptTemplateEditView[],
  ) => void;
  onRestoreStage1DirectPrompts: () => void;
  onSaveStage1TaskTimeout: (timeoutSeconds: number) => void;
  onOpenIndexScheme: () => void;
  onReloadStage2Settings: () => void;
  onSaveStage2AdditionalPrompt: (additionalPrompt: string) => Promise<void>;
  onSaveStage2TaskPrompt: (
    pipelineId: string,
    pipelineVersion: number,
    promptEntryId: string,
    taskTemplate: string,
  ) => Promise<void>;
  onCloseIndexScheme: () => void;
  onSaveIndexScheme: (
    customFields: ResourceIndexCustomFieldDefinition[],
    profileId: string,
    defaultMaxOutputTokens: number,
  ) => void;
  knowledgeWorkspace: ReactNode;
}>) {
  const [directPromptDrafts, setDirectPromptDrafts] = useState<
    Record<string, ResourceStage1DirectPromptTemplateEditView>
  >({});
  const previousDirectPromptCatalog =
    useRef<ResourceStage1DirectPromptCatalogView | null>(null);

  useEffect(() => {
    const previousCatalog = previousDirectPromptCatalog.current;
    previousDirectPromptCatalog.current = directPromptCatalog;
    setDirectPromptDrafts((current) =>
      stage1DirectPromptDraftsForCatalog(
        directPromptCatalog,
        previousCatalog,
        current,
      ),
    );
  }, [directPromptCatalog]);

  const changedDirectPromptEdits = (
    directPromptCatalog?.templates ?? []
  ).flatMap((template) => {
    const draft = directPromptDrafts[template.prompt_id];
    return draft !== undefined && stage1DirectPromptEditDiffers(template, draft)
      ? [draft]
      : [];
  });
  const directPromptDraftsValid = changedDirectPromptEdits.every(
    stage1DirectPromptEditIsValid,
  );

  function updateDirectPromptDraft(
    promptId: string,
    update: (
      current: ResourceStage1DirectPromptTemplateEditView,
    ) => ResourceStage1DirectPromptTemplateEditView,
  ) {
    setDirectPromptDrafts((current) => {
      const template = directPromptCatalog?.templates.find(
        (candidate) => candidate.prompt_id === promptId,
      );
      const existing =
        current[promptId] ??
        (template === undefined
          ? undefined
          : stage1DirectPromptEditForTemplate(template));
      return existing === undefined
        ? current
        : { ...current, [promptId]: update(existing) };
    });
  }

  return (
    <section
      className="system-surface resource-index-settings"
      aria-labelledby="resource-index-settings-title"
    >
      <header className="resource-index-subpage__header">
        <button
          type="button"
          title="返回资源管理器"
          aria-label="返回资源管理器"
          onClick={onBack}
          {...effectAttributes("press_feedback")}
        >
          <ArrowLeft size={17} aria-hidden="true" />
        </button>
        <div className="resource-index-review__direct-value">
          <Settings2 size={19} aria-hidden="true" />
          <h1 id="resource-index-settings-title">索引设置</h1>
        </div>
      </header>
      <ResourceManagerFeedback error={error} notice={notice} />

      {stage === "knowledge" ? null : (
        <div className="resource-index-settings__global">
          <div className="resource-index-review__direct-value">
            <strong>分类管道</strong>
            <span role={pipelineCatalogError === null ? undefined : "alert"}>
              {pipelineCatalogError ?? "第一、第二阶段引用的分类目录与解释"}
            </span>
          </div>
          <button
            type="button"
            disabled={busy !== null}
            onClick={onOpenPipelines}
            {...effectAttributes("press_feedback")}
          >
            {busy === "pipeline" ? (
              <LoaderCircle
                className="resource-manager__spinner"
                size={16}
                aria-hidden="true"
              />
            ) : (
              <Workflow size={16} aria-hidden="true" />
            )}
            打开分类管道
          </button>
        </div>
      )}

      <ResourceIndexStageNavigation
        stage={stage}
        label="索引设置阶段"
        surface="settings"
        onStageChange={onStageChange}
      />

      <div className="resource-index-settings__stage resource-table-page">
        {stage === "knowledge" ? (
          knowledgeWorkspace
        ) : (
          <>
            {stage !== "facts" ? null : executionBinding === null ||
              executionBindingDraft === null ? (
              <section
                className="resource-manager__execution-binding resource-manager__execution-binding--unavailable"
                aria-label="第一阶段索引执行配置"
                aria-busy={executionBindingLoading}
              >
                <div className="resource-manager__execution-binding-heading">
                  <strong>第一阶段模型</strong>
                  <span
                    role={executionBindingError === null ? undefined : "alert"}
                  >
                    {executionBindingLoading
                      ? "正在读取 LLM 工作台模型配置"
                      : (executionBindingError ?? "索引执行配置暂不可用")}
                  </span>
                </div>
                <button
                  type="button"
                  disabled={executionBindingLoading}
                  onClick={onReloadBinding}
                  {...effectAttributes("press_feedback")}
                >
                  <RefreshCw size={16} aria-hidden="true" />
                  重新加载
                </button>
              </section>
            ) : (
              <ResourceExecutionBindingPanel
                state={executionBinding}
                draft={executionBindingDraft}
                busy={busy !== null}
                onDraftChange={onBindingDraftChange}
                onSave={onSaveBinding}
              />
            )}

            {stage !== "facts" ? null : (
              <ResourceStage1DirectSettings
                catalog={directPromptCatalog}
                workflow={stage1Workflow}
                fieldContracts={stage1FieldContracts}
                taskTimeoutSeconds={
                  indexScheme?.stage1_task_timeout_seconds ?? 1_200
                }
                drafts={directPromptDrafts}
                busy={busy !== null}
                schemeAvailable={indexScheme !== null}
                changedEdits={changedDirectPromptEdits}
                draftsValid={directPromptDraftsValid}
                onDraftChange={updateDirectPromptDraft}
                onSaveTaskTimeout={onSaveStage1TaskTimeout}
                onSave={onSaveStage1DirectPromptEdits}
                onRestoreDefaults={onRestoreStage1DirectPrompts}
              />
            )}

            {stage !== "information" ? null : (
              <ResourceStage2SettingsView
                snapshot={stage2Settings}
                error={stage2SettingsError}
                onRetry={onReloadStage2Settings}
                promptBusy={busy === "stage2_prompt_save"}
                onSaveAdditionalPrompt={onSaveStage2AdditionalPrompt}
                onTaskTemplateChange={(
                  pipelineId,
                  pipelineVersion,
                  promptEntryId,
                  taskTemplate,
                ) => {
                  void onSaveStage2TaskPrompt(
                    pipelineId,
                    pipelineVersion,
                    promptEntryId,
                    taskTemplate,
                  );
                }}
                onRestoreAdditionalPrompt={() =>
                  onSaveStage2AdditionalPrompt("")
                }
                onOpenStage1Classifications={() => {
                  onStageChange("facts");
                  onOpenIndexScheme();
                }}
              />
            )}
          </>
        )}
      </div>

      {showIndexScheme && indexScheme !== null ? (
        <IndexSchemeDialog
          scheme={indexScheme}
          busy={busy === "scheme"}
          onClose={onCloseIndexScheme}
          onSave={onSaveIndexScheme}
        />
      ) : null}
    </section>
  );
}

export const RESOURCE_STAGE1_TASK_TIMEOUT_MINUTES_MIN = 1;
export const RESOURCE_STAGE1_TASK_TIMEOUT_MINUTES_MAX = 24 * 60;

export function resourceStage1TaskTimeoutMinutesIsValid(
  value: number,
): boolean {
  return (
    Number.isInteger(value) &&
    value >= RESOURCE_STAGE1_TASK_TIMEOUT_MINUTES_MIN &&
    value <= RESOURCE_STAGE1_TASK_TIMEOUT_MINUTES_MAX
  );
}

export function ResourceStage1DirectSettings({
  catalog,
  workflow,
  fieldContracts = [],
  taskTimeoutSeconds,
  drafts,
  busy,
  schemeAvailable,
  changedEdits,
  draftsValid,
  onDraftChange,
  onSaveTaskTimeout,
  onSave,
  onRestoreDefaults,
}: Readonly<{
  catalog: ResourceStage1DirectPromptCatalogView | null;
  workflow: Stage1WorkflowPresentationView | null;
  fieldContracts?: readonly ResourceIndexPipelineFieldContract[];
  taskTimeoutSeconds: number;
  drafts: Readonly<Record<string, ResourceStage1DirectPromptTemplateEditView>>;
  busy: boolean;
  schemeAvailable: boolean;
  changedEdits: readonly ResourceStage1DirectPromptTemplateEditView[];
  draftsValid: boolean;
  onDraftChange: (
    promptId: string,
    update: (
      current: ResourceStage1DirectPromptTemplateEditView,
    ) => ResourceStage1DirectPromptTemplateEditView,
  ) => void;
  onSaveTaskTimeout: (timeoutSeconds: number) => void;
  onSave: (
    edits: readonly ResourceStage1DirectPromptTemplateEditView[],
  ) => void;
  onRestoreDefaults: () => void;
}>) {
  const [taskTimeoutMinutesDraft, setTaskTimeoutMinutesDraft] = useState(() =>
    String(taskTimeoutSeconds / 60),
  );

  useEffect(() => {
    setTaskTimeoutMinutesDraft(String(taskTimeoutSeconds / 60));
  }, [taskTimeoutSeconds]);

  const taskTimeoutMinutes = Number(taskTimeoutMinutesDraft);
  const taskTimeoutValid =
    resourceStage1TaskTimeoutMinutesIsValid(taskTimeoutMinutes);
  const taskTimeoutChanged =
    taskTimeoutValid && taskTimeoutMinutes * 60 !== taskTimeoutSeconds;

  return (
    <section
      className="resource-index-settings__direct"
      aria-labelledby="resource-stage1-direct-title"
    >
      <div className="resource-index-settings__section-heading">
        <div>
          <strong id="resource-stage1-direct-title">第一阶段索引流程</strong>
          <span>
            {workflow === null
              ? "后端流程定义尚未载入"
              : `流程修订 ${workflow.workflow_revision}`}
          </span>
        </div>
      </div>

      <section
        className="resource-index-settings__stage1-timeout"
        aria-label="第一阶段任务总时限"
      >
        <div>
          <TimerReset size={17} aria-hidden="true" />
          <strong>第一阶段任务总时限</strong>
          <span>{taskTimeoutSeconds / 60} 分钟</span>
        </div>
        <label>
          <span>分钟</span>
          <input
            type="number"
            min={RESOURCE_STAGE1_TASK_TIMEOUT_MINUTES_MIN}
            max={RESOURCE_STAGE1_TASK_TIMEOUT_MINUTES_MAX}
            step={1}
            value={taskTimeoutMinutesDraft}
            disabled={busy || !schemeAvailable}
            aria-invalid={!taskTimeoutValid}
            onChange={(event) =>
              setTaskTimeoutMinutesDraft(event.currentTarget.value)
            }
          />
        </label>
        <button
          type="button"
          disabled={busy || !schemeAvailable || !taskTimeoutChanged}
          onClick={() => onSaveTaskTimeout(taskTimeoutMinutes * 60)}
          {...effectAttributes("press_feedback")}
        >
          <Save size={16} aria-hidden="true" />
          保存时限
        </button>
        {taskTimeoutValid ? null : (
          <span
            className="resource-index-settings__stage1-timeout-error"
            role="alert"
          >
            请输入 1 到 1440 的整数分钟数
          </span>
        )}
      </section>

      <ResourceStage1WorkflowCanvas workflow={workflow} />

      <ResourceStage1FieldContractTable fields={fieldContracts} />

      {catalog === null ? null : (
        <section
          className="resource-index-settings__direct-common-constraints"
          aria-label="第一阶段公共约束"
        >
          <div className="resource-index-settings__direct-common-constraints-heading">
            <strong>公共约束</strong>
            <span>由系统保护，每个长链节点都会自动附加</span>
          </div>
          <pre>{catalog.common_constraints}</pre>
        </section>
      )}

      <div className="resource-index-settings__section-heading resource-index-settings__direct-heading">
        <div>
          <strong>长链提示词</strong>
          <span>五段文本按流程顺序实际组合，并在创建会话时冻结</span>
        </div>
        <div>
          <button
            type="button"
            disabled={busy || catalog === null}
            title="恢复并保存系统默认提示词"
            onClick={onRestoreDefaults}
            {...effectAttributes("press_feedback")}
          >
            <RotateCcw size={16} aria-hidden="true" />
            恢复默认
          </button>
          <button
            type="button"
            disabled={
              busy ||
              changedEdits.length === 0 ||
              !draftsValid ||
              catalog === null
            }
            title={draftsValid ? "保存已修改的长链提示词" : "任务模板不能为空"}
            onClick={() => onSave(changedEdits)}
            {...effectAttributes("press_feedback")}
          >
            <Save size={16} aria-hidden="true" />
            保存提示词
          </button>
        </div>
      </div>

      {catalog === null ? (
        <div className="resource-index-settings__preview">
          <p role="status">长链提示词尚未载入</p>
        </div>
      ) : (
        <div className="resource-index-settings__direct-template-grid">
          {[...catalog.templates]
            .filter((template) => template.prompt_id !== "stage1.verification")
            .sort(
              (left, right) =>
                stage1DirectPromptOrder(left.prompt_id) -
                  stage1DirectPromptOrder(right.prompt_id) ||
                left.prompt_id.localeCompare(right.prompt_id),
            )
            .map((template) => {
              const draft =
                drafts[template.prompt_id] ??
                stage1DirectPromptEditForTemplate(template);
              return (
                <ResourceStage1DirectPromptEditor
                  key={template.prompt_id}
                  template={template}
                  draft={draft}
                  busy={busy}
                  onChange={(next) =>
                    onDraftChange(template.prompt_id, () => next)
                  }
                />
              );
            })}
        </div>
      )}
    </section>
  );
}

function ResourceStage1FieldContractTable({
  fields,
}: Readonly<{
  fields: readonly ResourceIndexPipelineFieldContract[];
}>) {
  const orderedFields = [...fields].sort((left, right) => {
    const leftIndex = RESOURCE_INDEX_REVIEW_FIELD_ORDER.indexOf(
      left.field_id as (typeof RESOURCE_INDEX_REVIEW_FIELD_ORDER)[number],
    );
    const rightIndex = RESOURCE_INDEX_REVIEW_FIELD_ORDER.indexOf(
      right.field_id as (typeof RESOURCE_INDEX_REVIEW_FIELD_ORDER)[number],
    );
    return (
      (leftIndex < 0 ? Number.MAX_SAFE_INTEGER : leftIndex) -
        (rightIndex < 0 ? Number.MAX_SAFE_INTEGER : rightIndex) ||
      left.field_id.localeCompare(right.field_id)
    );
  });
  const page = useResourceTablePages(orderedFields);

  return (
    <section
      className="resource-index-settings__stage1-fields"
      aria-label="第一阶段统一事实字段"
    >
      <div className="resource-index-settings__section-heading">
        <div>
          <strong>统一事实字段</strong>
          <span>所有分类使用同一字段目录；分类不会增删这些字段</span>
        </div>
      </div>
      {orderedFields.length === 0 ? (
        <p role="status">统一事实字段尚未载入</p>
      ) : (
        <ResourceTable
          label="统一事实字段表"
          viewportClassName="resource-index-settings__stage1-fields-scroll"
          columns={resourceTableColumns([["字段", 172, 96], ["控制", 69, 56], ["值结构", 138, 76], ["字段解释与填写要求", 380, 148]])}
          scrollKey={page.pageKey}
          pager={<WorkListPager {...page.pager} label="统一事实字段表分页" />}
        >
            <tbody>
              {page.rows.map((field) => (
                <tr key={field.field_id}>
                  <th scope="row">
                    <strong>{field.display_name}</strong>
                    <code>{field.field_id}</code>
                  </th>
                  <td>{field.minimum_values > 0 ? "必填" : "选填"}</td>
                  <td>
                    {stage1FieldValueTypeLabel(field.value_type)} ·{" "}
                    {field.cardinality === "multiple" ? "多值" : "单值"} ·{" "}
                    {field.minimum_values} 至 {field.maximum_values} 项
                  </td>
                  <td>
                    <p>{field.explanation}</p>
                    <p>{field.filling_requirement}</p>
                    {field.json_object_contract === null ? null : (
                      <dl>
                        {field.json_object_contract.properties.map(
                          (property) => (
                            <div key={property.property_id}>
                              <dt>
                                {property.display_name} ({property.property_id})
                              </dt>
                              <dd>
                                {property.explanation}{" "}
                                {property.filling_requirement}
                              </dd>
                            </div>
                          ),
                        )}
                      </dl>
                    )}
                  </td>
                </tr>
              ))}
            </tbody>
        </ResourceTable>
      )}
    </section>
  );
}

function stage1FieldValueTypeLabel(
  valueType: ResourceIndexPipelineFieldContract["value_type"],
): string {
  const labels: Record<
    ResourceIndexPipelineFieldContract["value_type"],
    string
  > = {
    text: "文本",
    long_text: "长文本",
    integer: "整数",
    decimal: "小数",
    boolean: "布尔值",
    url: "网址",
    date: "日期",
    json_object: "结构化对象",
  };
  return labels[valueType];
}

function ResourceStage1DirectPromptEditor({
  template,
  draft,
  busy,
  onChange,
}: Readonly<{
  template: ResourceStage1DirectPromptTemplateView;
  draft: ResourceStage1DirectPromptTemplateEditView;
  busy: boolean;
  onChange: (draft: ResourceStage1DirectPromptTemplateEditView) => void;
}>) {
  const trigger = stage1DirectPromptTrigger(template.prompt_id);
  const valid = stage1DirectPromptEditIsValid(draft);

  return (
    <article
      className="resource-index-settings__direct-template"
      data-valid={valid ? "true" : "false"}
    >
      <header>
        <div>
          <strong>{template.display_name}</strong>
          <span>{trigger}</span>
        </div>
        <span>v{template.version}</span>
      </header>
      <label className="resource-index-settings__task-template">
        <span>任务模板</span>
        <textarea
          rows={9}
          value={draft.task_template}
          disabled={busy}
          aria-invalid={!valid}
          onChange={(event) =>
            onChange({ ...draft, task_template: event.currentTarget.value })
          }
        />
      </label>
      {valid ? null : (
        <p className="resource-index-settings__prompt-error" role="alert">
          任务模板不能为空，且不得超过 24 KB。
        </p>
      )}
    </article>
  );
}

function stage1DirectPromptOrder(promptId: string): number {
  switch (promptId) {
    case "stage1.boundary":
      return 0;
    case "stage1.fact":
      return 1;
    case "stage1.dirty_followup":
      return 2;
    case "stage1.consistency_review":
      return 3;
    case "stage1.classification":
      return 4;
    default:
      return Number.MAX_SAFE_INTEGER;
  }
}

function stage1DirectPromptTrigger(promptId: string): string {
  switch (promptId) {
    case "stage1.boundary":
      return "正式结构中的资源项数为 0 时运行";
    case "stage1.fact":
      return "资源结构确定后，为每个资源项运行";
    case "stage1.dirty_followup":
      return "统一事实草稿存在暂无或不确定字段时运行";
    case "stage1.consistency_review":
      return "统一事实及必要补查完成后运行";
    case "stage1.classification":
      return "一致性审查完成后，动态载入分类标题和解释";
    default:
      return "由当前第一阶段流程按顺序运行";
  }
}

function ResourceStage1WorkflowCanvas({
  workflow,
}: Readonly<{
  workflow: Stage1WorkflowPresentationView | null;
}>) {
  const [zoom, setZoom] = useState(1);
  const [offset, setOffset] = useState({ x: 0, y: 0 });
  const drag = useRef<Readonly<{
    pointerId: number;
    startX: number;
    startY: number;
    originX: number;
    originY: number;
  }> | null>(null);
  const layout = useMemo(() => {
    if (workflow === null) return null;
    return layoutResourceDag(
      workflow.nodes,
      workflow.edges,
      ["freeze_inputs"],
      {
        nodeWidth: STAGE1_WORKFLOW_NODE_WIDTH,
        nodeHeight: STAGE1_WORKFLOW_NODE_HEIGHT,
        columnGap: 58,
        rowGap: 26,
        padding: 24,
      },
    );
  }, [workflow]);

  if (workflow === null || layout === null) {
    return (
      <div className="resource-stage1-workflow resource-stage1-workflow--empty">
        <span>第一阶段流程图尚未载入</span>
      </div>
    );
  }

  return (
    <section
      className="resource-stage1-workflow"
      aria-label="第一阶段只读流程图"
    >
      <header>
        <span>流程图</span>
        <button
          type="button"
          title="还原流程图视图"
          aria-label="还原流程图视图"
          onClick={() => {
            setZoom(1);
            setOffset({ x: 0, y: 0 });
          }}
          {...effectAttributes("press_feedback")}
        >
          <RotateCcw size={15} aria-hidden="true" />
        </button>
      </header>
      <div
        className="resource-stage1-workflow__viewport"
        onWheel={(event) => {
          event.preventDefault();
          const bounds = event.currentTarget.getBoundingClientRect();
          const cursor = {
            x: event.clientX - bounds.left,
            y: event.clientY - bounds.top,
          };
          const nextZoom = Math.min(
            1.6,
            Math.max(0.6, zoom - event.deltaY * 0.001),
          );
          if (nextZoom === zoom) return;
          const scale = nextZoom / zoom;
          setOffset((current) => ({
            x: cursor.x - (cursor.x - current.x) * scale,
            y: cursor.y - (cursor.y - current.y) * scale,
          }));
          setZoom(nextZoom);
        }}
        onPointerDown={(event) => {
          drag.current = {
            pointerId: event.pointerId,
            startX: event.clientX,
            startY: event.clientY,
            originX: offset.x,
            originY: offset.y,
          };
          event.currentTarget.setPointerCapture(event.pointerId);
        }}
        onPointerMove={(event) => {
          const current = drag.current;
          if (current === null || current.pointerId !== event.pointerId) return;
          setOffset({
            x: current.originX + event.clientX - current.startX,
            y: current.originY + event.clientY - current.startY,
          });
        }}
        onPointerUp={(event) => {
          if (drag.current?.pointerId !== event.pointerId) return;
          drag.current = null;
          if (event.currentTarget.hasPointerCapture(event.pointerId)) {
            event.currentTarget.releasePointerCapture(event.pointerId);
          }
        }}
        onPointerCancel={() => {
          drag.current = null;
        }}
      >
        <div
          className="resource-stage1-workflow__track"
          style={{
            width: layout.width,
            height: layout.height,
            transform: `translate(${offset.x}px, ${offset.y}px) scale(${zoom})`,
          }}
        >
          <svg
            className="resource-stage1-workflow__edges"
            width={layout.width}
            height={layout.height}
            aria-hidden="true"
          >
            <defs>
              <marker
                id="resource-stage1-workflow-arrow"
                markerWidth="7"
                markerHeight="7"
                refX="6"
                refY="3.5"
                orient="auto"
              >
                <path d="M 0 0 L 7 3.5 L 0 7 z" />
              </marker>
            </defs>
            {workflow.edges.map((edge) => {
              const from = layout.positions.get(edge.from_node);
              const to = layout.positions.get(edge.to_node);
              if (from === undefined || to === undefined) return null;
              const x1 = from.x + STAGE1_WORKFLOW_NODE_WIDTH;
              const y1 = from.y + STAGE1_WORKFLOW_NODE_HEIGHT / 2;
              const x2 = to.x;
              const y2 = to.y + STAGE1_WORKFLOW_NODE_HEIGHT / 2;
              const bend = Math.max(26, (x2 - x1) / 2);
              const label = edge.condition ?? "继续";
              return (
                <g
                  key={`${edge.from_node}:${edge.to_node}:${edge.condition ?? ""}`}
                >
                  <path
                    d={`M ${x1} ${y1} C ${x1 + bend} ${y1}, ${x2 - bend} ${y2}, ${x2} ${y2}`}
                    markerEnd="url(#resource-stage1-workflow-arrow)"
                  />
                  <text x={(x1 + x2) / 2} y={(y1 + y2) / 2 - 7}>
                    {label}
                  </text>
                </g>
              );
            })}
          </svg>
          {layout.nodes.map(({ node, x, y }) => (
            <article
              className="resource-stage1-workflow__node"
              data-kind={node.kind}
              key={node.node_id}
              style={{ left: x, top: y }}
            >
              <strong>{node.label}</strong>
              {node.condition === null ? null : <span>{node.condition}</span>}
            </article>
          ))}
        </div>
      </div>
    </section>
  );
}

export function resourceIndexReviewFactFieldColumns(
  units: readonly ResourceIndexReviewUnitView[],
): readonly ResourceFactFieldDefinition[] {
  const columns: ResourceFactFieldDefinition[] = [];
  const seen = new Set<string>();
  const append = (definition: ResourceFactFieldDefinition) => {
    if (
      seen.has(definition.field_id) ||
      !resourceIndexReviewFieldIsVisible(definition.field_id)
    ) {
      return;
    }
    seen.add(definition.field_id);
    columns.push(definition);
  };
  for (const unit of units) {
    if (unit.kind !== "fact") continue;
    for (const contract of unit.frozen_schema?.field_contracts ?? []) {
      append(contract);
    }
    for (const fact of [
      ...unit.fact_snapshot.generated_values,
      ...unit.fact_snapshot.human_overrides,
    ]) {
      const builtin = BUILTIN_RESOURCE_FACT_FIELD_DEFINITIONS.find(
        (definition) => definition.field_id === fact.value.field_id,
      );
      append(
        builtin ?? {
          field_id: fact.value.field_id,
          display_name: fact.value.field_id,
        },
      );
    }
    for (const required of unit.fact_snapshot.required_facts) {
      const builtin = BUILTIN_RESOURCE_FACT_FIELD_DEFINITIONS.find(
        (definition) => definition.field_id === required.field_id,
      );
      append(
        builtin ?? {
          field_id: required.field_id,
          display_name: required.field_id,
        },
      );
    }
  }
  const order = new Map<string, number>(
    RESOURCE_INDEX_REVIEW_FIELD_ORDER.map((fieldId, index) => [fieldId, index]),
  );
  return columns.sort((left, right) => {
    const leftOrder = order.get(left.field_id);
    const rightOrder = order.get(right.field_id);
    if (leftOrder !== undefined || rightOrder !== undefined) {
      return (
        (leftOrder ?? Number.MAX_SAFE_INTEGER) -
        (rightOrder ?? Number.MAX_SAFE_INTEGER)
      );
    }
    return 0;
  });
}

function ResourceIndexReviewFieldCell({
  fact,
  busy,
  onChange,
}: Readonly<{
  fact: ResourceIndexReviewFieldSummary | undefined;
  busy: boolean;
  onChange: (fieldDraft: ResourceReviewFieldDraft) => void;
}>) {
  if (fact === undefined) {
    return <span className="resource-manager__empty-value">不适用</span>;
  }
  const status =
    fact.status === "known" ||
    (fact.status === "not_available" && fact.notAvailableAllowed)
      ? fact.status
      : "";
  const showsStatusControl = fact.notAvailableAllowed || status === "";
  return (
    <div
      className={`resource-index-review__field-cell${
        fact.requiresInput ? " resource-index-review__field-cell--required" : ""
      }${
        showsStatusControl
          ? ""
          : " resource-index-review__field-cell--value-only"
      }`}
    >
      <textarea
        rows={fact.cardinality === "multiple" ? 2 : 1}
        aria-label={`编辑 ${fact.displayName}`}
        value={fact.editorValue}
        placeholder={
          fact.status === "not_available" || fact.fieldId === "fact.series"
            ? "暂无"
            : fact.cardinality === "multiple"
              ? "每行一个值"
              : "待填写"
        }
        disabled={busy || fact.status === "not_available"}
        onChange={(event) =>
          onChange({ status: "known", value: event.currentTarget.value })
        }
      />
      {showsStatusControl ? (
        <select
          aria-label={`设置 ${fact.displayName} 的审查状态`}
          value={status}
          disabled={busy}
          onChange={(event) => {
            const nextStatus = event.currentTarget.value;
            onChange(
              nextStatus === "not_available"
                ? { status: "not_available", value: "" }
                : { status: "known", value: fact.editorValue },
            );
          }}
        >
          {status === "" ? <option value="">待处理</option> : null}
          <option value="known">填写值</option>
          {fact.notAvailableAllowed ? (
            <option value="not_available">暂无</option>
          ) : null}
        </select>
      ) : null}
    </div>
  );
}

type ResourceIndexReviewFactRecordRow =
  | ResourceIndexReviewTablePackageFactRow
  | ResourceIndexReviewTableFactRow;

const RESOURCE_INDEX_REVIEW_QUICK_FIELD_GROUPS = [
  {
    id: "standard-name",
    label: "标准名称",
    fieldIds: ["fact.official_original_names"],
  },
  {
    id: "origin",
    label: "国家/地区",
    fieldIds: ["fact.origin_regions"],
  },
  {
    id: "creator",
    label: "作者/主体",
    fieldIds: ["fact.creators"],
  },
  {
    id: "alternate-names",
    label: "译名/别名",
    fieldIds: ["fact.translated_names", "fact.aliases"],
  },
  {
    id: "release-date",
    label: "发行日期",
    fieldIds: ["fact.release_date"],
  },
] as const;

function resourceIndexReviewQuickFieldFallback(
  row: ResourceIndexReviewFactRecordRow,
  groupId: (typeof RESOURCE_INDEX_REVIEW_QUICK_FIELD_GROUPS)[number]["id"],
): readonly string[] {
  if (row.kind !== "fact") return [];
  switch (groupId) {
    case "standard-name":
      return row.identity.officialOriginalNames;
    case "origin":
      return row.identity.originRegions;
    case "alternate-names":
      return [...row.identity.translatedNames, ...row.identity.aliases];
    case "creator":
    case "release-date":
      return [];
  }
}

function ResourceIndexReviewQuickFacts({
  row,
  busy,
  onFieldDraftChange,
}: Readonly<{
  row: ResourceIndexReviewFactRecordRow;
  busy: boolean;
  onFieldDraftChange: (
    unit: ResourceIndexReviewFactUnitView,
    itemId: string | null,
    fieldId: string,
    fieldDraft: ResourceReviewFieldDraft,
  ) => void;
}>) {
  const itemId = row.kind === "fact" ? row.item.item_id : null;
  return (
    <div className="resource-index-review__quick-facts">
      {RESOURCE_INDEX_REVIEW_QUICK_FIELD_GROUPS.map((group) => {
        const facts = group.fieldIds.flatMap((fieldId) => {
          const fact = row.facts.find(
            (candidate) => candidate.fieldId === fieldId,
          );
          return fact === undefined ? [] : [fact];
        });
        const fallback = resourceIndexReviewQuickFieldFallback(row, group.id);
        return (
          <div
            key={group.id}
            className="resource-index-review__quick-field"
            data-field-group={group.id}
          >
            <span className="resource-index-review__quick-label">
              {group.label}
            </span>
            {facts.length === 0 ? (
              <span className="resource-index-review__quick-readonly">
                {fallback.length === 0
                  ? "不适用"
                  : identityListOrUnavailable(fallback)}
              </span>
            ) : (
              <div className="resource-index-review__quick-values">
                {facts.map((fact) => (
                  <div
                    key={fact.fieldId}
                    className="resource-index-review__quick-value"
                  >
                    {facts.length > 1 ? (
                      <small>{fact.displayName}</small>
                    ) : null}
                    <ResourceIndexReviewFieldCell
                      fact={fact}
                      busy={busy}
                      onChange={(fieldDraft) =>
                        onFieldDraftChange(
                          row.unit,
                          itemId,
                          fact.fieldId,
                          fieldDraft,
                        )
                      }
                    />
                  </div>
                ))}
              </div>
            )}
          </div>
        );
      })}
    </div>
  );
}

function resourceIndexReviewFactRecordStatus(
  row: ResourceIndexReviewFactRecordRow,
): string {
  if (row.requiresInput) {
    const requiredCount = row.facts.filter((fact) => fact.requiresInput).length;
    return requiredCount > 0
      ? `必须编辑红色字段（${requiredCount}）`
      : "必须补全审查决定";
  }
  if (row.unitHeld) return "同组仍有必填项";
  return "单元可保存";
}

function ResourceIndexReviewFactRecord({
  row,
  busy,
  readOnly,
  onClassificationDraftChange,
  onFieldDraftChange,
  onView,
}: Readonly<{
  row: ResourceIndexReviewFactRecordRow;
  busy: boolean;
  readOnly: boolean;
  onClassificationDraftChange: (
    unit: ResourceIndexReviewFactUnitView,
    itemId: string,
    classificationId: string | null,
  ) => void;
  onFieldDraftChange: (
    unit: ResourceIndexReviewFactUnitView,
    itemId: string | null,
    fieldId: string,
    fieldDraft: ResourceReviewFieldDraft,
  ) => void;
  onView: (unitId: string, entryId: string, itemId: string | null) => void;
}>) {
  const itemId = row.kind === "fact" ? row.item.item_id : null;
  const displayName =
    row.kind === "fact" ? row.identity.displayName : row.unit.package_name;
  const containment = row.kind === "fact" ? row.containment : "资源包级事实";
  const status = resourceIndexReviewFactRecordStatus(row);
  return (
    <li
      className={`resource-index-review__record${
        row.requiresInput ? " resource-index-review__row--required" : ""
      }`}
      data-record-kind={row.kind}
    >
      <div className="resource-index-review__record-identity">
        <span title={row.unit.package_name}>{row.unit.package_name}</span>
        <strong title={displayName}>{displayName}</strong>
        <small title={containment}>{containment}</small>
        <small className="resource-index-review__legacy">
          {readOnly ? "旧版索引，只读" : "旧版索引，可继续审核"}
        </small>
      </div>

      <ResourceIndexReviewQuickFacts
        row={row}
        busy={busy || readOnly}
        onFieldDraftChange={onFieldDraftChange}
      />

      <div className="resource-index-review__decision">
        {row.kind === "fact" ? (
          <label className="resource-index-review__classification">
            <span>分类</span>
            <select
              aria-label={`分类 ${displayName}`}
              value={row.classification ?? ""}
              disabled={busy || readOnly}
              onChange={(event) =>
                onClassificationDraftChange(
                  row.unit,
                  row.item.item_id,
                  event.currentTarget.value || null,
                )
              }
            >
              <option value="">待填写</option>
              {row.legacyClassification && row.classification !== null ? (
                <option value={row.classification}>
                  {row.classification}（不在本任务冻结分类中）
                </option>
              ) : null}
              {(row.unit.frozen_schema?.classification_options ?? []).map(
                (classification) => (
                  <option
                    key={classification.classification_id}
                    value={classification.classification_id}
                  >
                    {classification.display_name}
                  </option>
                ),
              )}
            </select>
          </label>
        ) : (
          <div className="resource-index-review__classification">
            <span>分类</span>
            <strong>不适用</strong>
          </div>
        )}
        <div className="resource-index-review__record-status">
          <span>审查状态</span>
          <strong
            className={
              row.requiresInput
                ? "resource-manager__value--unresolved"
                : undefined
            }
          >
            {status}
          </strong>
        </div>
        <div className="resource-index-review__actions">
          <button
            type="button"
            title={`查看 ${displayName} 的完整字段、来源与证据`}
            aria-label={`查看 ${displayName} 的完整字段、来源与证据`}
            onClick={() => onView(row.unit.unit_id, row.unit.entry_id, itemId)}
            {...effectAttributes("press_feedback")}
          >
            <Eye size={15} aria-hidden="true" />
            查看
          </button>
        </div>
      </div>
    </li>
  );
}

function ResourceIndexReviewBoundaryRecord({
  row,
  busy,
  onView,
  onOpenStructure,
}: Readonly<{
  row: ResourceIndexReviewTableBoundaryRow;
  busy: boolean;
  onView: () => void;
  onOpenStructure?: () => void;
}>) {
  const label =
    row.review.source_label?.trim() ||
    row.review.boundary_relative_path ||
    "待确认边界";
  const containingGroup = row.review.containing_group ?? "待确认边界";
  const status = "旧结构判断，只读";
  return (
    <li
      className={`resource-index-review__record resource-index-review__record--boundary ${
        row.requiresInput
          ? "resource-index-review__row--required"
          : "resource-index-review__row--structural"
      }`}
      data-record-kind="boundary"
    >
      <div className="resource-index-review__record-identity">
        <span title={row.unit.package_name}>{row.unit.package_name}</span>
        <strong title={label}>{label}</strong>
        <small title={containingGroup}>{containingGroup}</small>
        <small className="resource-index-review__legacy">旧版结构记录</small>
      </div>
      <div className="resource-index-review__boundary-overview">
        <span>边界判断</span>
        <strong title={row.review.reason}>{row.review.reason}</strong>
      </div>
      <div className="resource-index-review__decision">
        <div className="resource-index-review__record-status">
          <span>审查状态</span>
          <strong
            className={
              row.requiresInput
                ? "resource-manager__value--unresolved"
                : undefined
            }
          >
            {status}
          </strong>
        </div>
        <div className="resource-index-review__actions resource-index-review__actions--boundary">
          <button
            type="button"
            title={`查看 ${label} 的完整结构判断`}
            aria-label={`查看 ${label} 的完整结构判断`}
            onClick={onView}
            {...effectAttributes("press_feedback")}
          >
            <Eye size={15} aria-hidden="true" />
            查看
          </button>
          <button
            type="button"
            disabled={busy || onOpenStructure === undefined}
            title="使用完整资源结构表调整资源项"
            onClick={onOpenStructure}
            {...effectAttributes("press_feedback")}
          >
            <FolderTree size={15} aria-hidden="true" />
            调整结构
          </button>
        </div>
      </div>
    </li>
  );
}

function ResourceBoundaryReviewDetailDialog({
  unit,
  review,
  onClose,
}: Readonly<{
  unit: ResourceIndexReviewBoundaryUnitView;
  review: ResourceIndexBoundaryReviewEntry;
  onClose: () => void;
}>) {
  const label =
    review.source_label?.trim() ||
    review.boundary_relative_path ||
    "待确认边界";
  return (
    <div className="resource-manager__modal-layer">
      <section
        className="resource-manager__detail-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="resource-boundary-review-detail-title"
      >
        <header>
          <div>
            <FolderSearch size={19} aria-hidden="true" />
            <div>
              <h2 id="resource-boundary-review-detail-title">{label}</h2>
              <span>{unit.package_name} · 结构判断</span>
            </div>
          </div>
          <button
            type="button"
            title="关闭"
            aria-label="关闭"
            onClick={onClose}
            {...effectAttributes("press_feedback")}
          >
            <X size={18} aria-hidden="true" />
          </button>
        </header>
        <div className="resource-manager__detail-content">
          <section>
            <h3>事实索引边界</h3>
            <dl className="resource-manager__detail-grid">
              <dt>资源包</dt>
              <dd>{unit.package_name}</dd>
              <dt>来源名称</dt>
              <dd>{label}</dd>
              <dt>包含关系</dt>
              <dd>{review.containing_group ?? "待确认边界"}</dd>
              <dt>相对边界</dt>
              <dd>{review.boundary_relative_path}</dd>
              <dt>需要人工判断的原因</dt>
              <dd>{review.reason}</dd>
            </dl>
          </section>
        </div>
      </section>
    </div>
  );
}

function ResourceStage1StructureReviewRecord({
  projection,
  busy,
  onOpenStructure,
}: Readonly<{
  projection: ResourceStage1StructureReviewProjectionView;
  busy: boolean;
  onOpenStructure?: (
    projection: ResourceStage1StructureReviewProjectionView,
  ) => void;
}>) {
  const proposalCount = projection.proposed_boundary_paths?.length ?? 0;
  return (
    <li
      className="resource-index-review__record resource-index-review__record--direct resource-index-review__record--direct-structure resource-index-review__row--required"
      data-review-engine="stage1-direct-structure"
    >
      <div className="resource-index-review__record-identity">
        <span>第一阶段 · 资源结构确认</span>
        <strong>{projection.candidates.length} 个资源候选</strong>
        <small>
          第 {projection.generation} 代 · {proposalCount} 个目录边界建议
        </small>
      </div>
      <div className="resource-index-review__direct-body">
        <p>
          Boundary
          结果仅作为目录勾选建议，不会直接生成正式资源项。请在完整目录中确认资源项边界。
        </p>
      </div>
      <div className="resource-index-review__decision">
        <div className="resource-index-review__record-status">
          <span>结构状态</span>
          <strong>等待人工确认；保存正式结构后才会建立事实索引</strong>
        </div>
        <button
          type="button"
          disabled={busy || onOpenStructure === undefined}
          onClick={() => onOpenStructure?.(projection)}
          {...effectAttributes("press_feedback")}
        >
          <FolderTree size={15} aria-hidden="true" />
          打开完整资源结构
        </button>
      </div>
    </li>
  );
}

type ResourceStage1ReviewCellTone =
  | "trusted"
  | "uncertain"
  | "optional"
  | "blocked";

type ResourceStage1ReviewCellKind = "identity" | "classification" | "field";

type ResourceStage1ReviewCellTarget = Readonly<{
  kind: ResourceStage1ReviewCellKind;
  fieldId: string;
  displayName: string;
  explanation: string;
  fillingRequirement: string;
  required: boolean;
  value: unknown;
  sources: readonly Readonly<{ locator: string; title: string }>[];
  draft: ResourceStage1DirectValueDraft;
  options?: readonly Readonly<{ value: string; label: string }>[];
  fieldContract?: ResourceIndexPipelineFieldContract;
}>;

type ResourceStage1DirectReviewFieldColumn = Readonly<{
  fieldId: string;
  displayName: string;
  explanation: string;
}>;

// Column metadata may be shared, but every row keeps its own frozen contract.
export function resourceStage1DirectReviewFieldColumns(
  reviews: readonly ResourceStage1ReviewProjectionView[],
): readonly ResourceStage1DirectReviewFieldColumn[] {
  const contractsByFieldId = new Map<
    string,
    ResourceIndexPipelineFieldContract[]
  >();
  for (const projection of reviews) {
    for (const contract of projection.frozen_schema.field_contracts) {
      const contracts = contractsByFieldId.get(contract.field_id);
      if (contracts === undefined) {
        contractsByFieldId.set(contract.field_id, [contract]);
      } else {
        contracts.push(contract);
      }
    }
  }
  return [...contractsByFieldId].flatMap(([fieldId, contracts]) => {
    const first = contracts[0];
    if (first === undefined) return [];
    const sameDefinition = contracts.every(
      (candidate) => JSON.stringify(candidate) === JSON.stringify(first),
    );
    return [
      {
        fieldId,
        displayName: sameDefinition ? first.display_name : fieldId,
        explanation: sameDefinition
          ? first.explanation
          : "此字段在不同冻结模式中定义不同；编辑器按本行冻结定义处理。",
      },
    ];
  });
}

export function resourceStage1DirectReviewRowFieldContract(
  projection: ResourceStage1ReviewProjectionView,
  unit: ResourceStage1ReviewUnitWithBinding,
  fieldId: string,
): ResourceIndexPipelineFieldContract | null {
  if (!unit.fact.fields.some((field) => field.field_id === fieldId)) {
    return null;
  }
  return (
    projection.frozen_schema.field_contracts.find(
      (contract) => contract.field_id === fieldId,
    ) ?? null
  );
}

type ResourceStage1ObjectRow = Readonly<Record<string, unknown>>;

function resourceStage1ObjectRows(value: unknown): ResourceStage1ObjectRow[] {
  const entries = Array.isArray(value)
    ? value
    : typeof value === "object" && value !== null
      ? [value]
      : [];
  return entries.flatMap((entry) =>
    typeof entry === "object" && entry !== null && !Array.isArray(entry)
      ? [{ ...(entry as Record<string, unknown>) }]
      : [],
  );
}

function resourceStage1ObjectPropertyText(
  row: ResourceStage1ObjectRow,
  property: ResourceIndexPipelineJsonObjectPropertyContract,
): string {
  const value = row[property.property_id];
  if (value === null || value === undefined) return "";
  if (property.cardinality === "multiple" && Array.isArray(value)) {
    return value.map((entry) => String(entry)).join("；");
  }
  return String(value);
}

function resourceStage1ObjectPropertyValue(
  text: string,
  property: ResourceIndexPipelineJsonObjectPropertyContract,
): unknown {
  const trimmed = text.trim();
  if (trimmed === "") return undefined;
  const values =
    property.cardinality === "multiple"
      ? trimmed
          .split(/[；\n]/u)
          .map((value) => value.trim())
          .filter((value) => value !== "")
      : [trimmed];
  const parsed = values.map((value) => {
    if (property.value_type === "integer") {
      return /^-?\d+$/u.test(value) ? Number.parseInt(value, 10) : value;
    }
    if (property.value_type === "decimal") {
      const candidate = Number(value);
      return Number.isFinite(candidate) ? candidate : value;
    }
    if (property.value_type === "boolean") {
      return value === "true" ? true : value === "false" ? false : value;
    }
    return value;
  });
  return property.cardinality === "multiple" ? parsed : parsed[0];
}

function resourceStage1ObjectValueIsValid(
  value: unknown,
  fieldContract: ResourceIndexPipelineFieldContract,
): boolean {
  const contract = fieldContract.json_object_contract;
  if (contract === null) return false;
  const entries =
    fieldContract.cardinality === "multiple"
      ? Array.isArray(value)
        ? value
        : []
      : typeof value === "object" && value !== null && !Array.isArray(value)
        ? [value]
        : [];
  if (
    entries.length < fieldContract.minimum_values ||
    entries.length > fieldContract.maximum_values
  ) {
    return false;
  }
  const knownProperties = new Set(
    contract.properties.map((property) => property.property_id),
  );
  return entries.every((entry) => {
    if (typeof entry !== "object" || entry === null || Array.isArray(entry)) {
      return false;
    }
    const row = entry as Record<string, unknown>;
    if (
      !contract.allow_additional_properties &&
      Object.keys(row).some((propertyId) => !knownProperties.has(propertyId))
    ) {
      return false;
    }
    return contract.properties.every((property) => {
      const propertyValue = row[property.property_id];
      const values =
        property.cardinality === "multiple"
          ? Array.isArray(propertyValue)
            ? propertyValue
            : []
          : propertyValue === undefined || propertyValue === null
            ? []
            : [propertyValue];
      if (
        values.length < property.minimum_values ||
        values.length > property.maximum_values
      ) {
        return false;
      }
      return values.every((candidate) => {
        if (property.value_type === "integer") {
          return typeof candidate === "number" && Number.isInteger(candidate);
        }
        if (property.value_type === "decimal") {
          return typeof candidate === "number" && Number.isFinite(candidate);
        }
        if (property.value_type === "boolean")
          return typeof candidate === "boolean";
        return typeof candidate === "string" && candidate.trim() !== "";
      });
    });
  });
}

type ResourceStage1NameObjectRow = Readonly<{
  name: string;
  language: string;
  qualifier: string;
}>;

function resourceStage1NameObjectRows(
  value: unknown,
  qualifierKey: "translation_kind" | "name_kind",
): ResourceStage1NameObjectRow[] {
  if (!Array.isArray(value)) return [];
  return value.flatMap((entry) => {
    if (typeof entry !== "object" || entry === null || Array.isArray(entry)) {
      return [];
    }
    const record = entry as Record<string, unknown>;
    return [
      {
        name:
          typeof record["name"] === "string"
            ? record["name"]
            : typeof record["名称"] === "string"
              ? record["名称"]
              : "",
        language:
          typeof record["language"] === "string"
            ? record["language"]
            : typeof record["语言"] === "string"
              ? record["语言"]
              : "",
        qualifier:
          typeof record[qualifierKey] === "string"
            ? record[qualifierKey]
            : typeof record[
                  qualifierKey === "translation_kind" ? "翻译性质" : "名称类型"
                ] === "string"
              ? String(
                  record[
                    qualifierKey === "translation_kind"
                      ? "翻译性质"
                      : "名称类型"
                  ],
                )
              : "",
      },
    ];
  });
}

function resourceStage1NameObjectValue(
  rows: readonly ResourceStage1NameObjectRow[],
  qualifierKey: "translation_kind" | "name_kind",
) {
  return rows.map((row) => ({
    name: row.name.trim(),
    ...(row.language.trim() === "" ? {} : { language: row.language.trim() }),
    [qualifierKey]: row.qualifier,
  }));
}

function resourceStage1NameObjectValueIsValid(
  value: unknown,
  qualifierKey: "translation_kind" | "name_kind",
): boolean {
  if (!Array.isArray(value) || value.length === 0) return false;
  const allowedQualifiers =
    qualifierKey === "translation_kind"
      ? new Set(["官方正式译名", "民间正式译名"])
      : new Set(["简称", "旧称"]);
  return value.every((entry) => {
    if (typeof entry !== "object" || entry === null || Array.isArray(entry)) {
      return false;
    }
    const record = entry as Record<string, unknown>;
    if (typeof record["name"] !== "string" || record["name"].trim() === "") {
      return false;
    }
    if (!allowedQualifiers.has(String(record[qualifierKey] ?? "")))
      return false;
    return (
      qualifierKey === "name_kind" ||
      (typeof record["language"] === "string" &&
        record["language"].trim() !== "")
    );
  });
}

function resourceStage1ReviewValueIsPresent(value: unknown): boolean {
  if (value === null || value === undefined) return false;
  if (typeof value === "string") return value.trim() !== "";
  if (Array.isArray(value)) return value.length > 0;
  return true;
}

function resourceStage1ReviewDraftValue(
  cell: Pick<ResourceStage1ReviewCellTarget, "value" | "draft">,
): unknown {
  if (cell.draft.mode === "replace") {
    return parseResourceStage1DirectReplacement(cell.draft.replacement).value;
  }
  if (cell.draft.mode === "not_available" || cell.draft.mode === "exception") {
    return null;
  }
  return cell.value;
}

type ResourceStage1ReviewCellState = Pick<
  ResourceStage1ReviewCellTarget,
  "required" | "value" | "draft"
> &
  Partial<
    Pick<
      ResourceStage1ReviewCellTarget,
      "kind" | "fieldId" | "options" | "fieldContract"
    >
  >;

export function resourceStage1ReviewCellTone(
  cell: ResourceStage1ReviewCellState,
): ResourceStage1ReviewCellTone {
  const value = resourceStage1ReviewDraftValue(cell);
  if (cell.kind === "classification") {
    const classificationValue =
      cell.draft.mode === "replace" ? cell.draft.replacement.trim() : value;
    const valid =
      typeof classificationValue === "string" &&
      cell.options?.some((option) => option.value === classificationValue) ===
        true;
    if (cell.draft.mode === "uncertain") return valid ? "uncertain" : "blocked";
    if (
      cell.draft.mode === "unresolved" ||
      cell.draft.mode === "not_available" ||
      cell.draft.mode === "exception"
    ) {
      return "blocked";
    }
    if (!valid) return "blocked";
    if (cell.draft.mode === "replace") return "trusted";
  }
  if (cell.draft.mode === "exception") {
    return cell.required ? "optional" : "blocked";
  }
  if (cell.draft.mode === "not_available") {
    return cell.required ? "uncertain" : "optional";
  }
  if (cell.draft.mode === "uncertain") {
    return cell.required ? "uncertain" : "optional";
  }
  if (cell.draft.mode === "unresolved") {
    return cell.required ? "blocked" : "optional";
  }
  if (
    cell.draft.mode === "replace" &&
    !parseResourceStage1DirectReplacement(cell.draft.replacement).ok
  ) {
    return "blocked";
  }
  if (
    cell.fieldId === "identity.translated_titles" &&
    resourceStage1ReviewValueIsPresent(value) &&
    !resourceStage1NameObjectValueIsValid(value, "translation_kind")
  ) {
    return "blocked";
  }
  if (
    cell.fieldId === "identity.short_or_former_titles" &&
    resourceStage1ReviewValueIsPresent(value) &&
    !resourceStage1NameObjectValueIsValid(value, "name_kind")
  ) {
    return "blocked";
  }
  if (
    cell.fieldContract?.json_object_contract !== null &&
    cell.fieldContract?.json_object_contract !== undefined &&
    resourceStage1ReviewValueIsPresent(value) &&
    !resourceStage1ObjectValueIsValid(value, cell.fieldContract)
  ) {
    return "blocked";
  }
  if (
    cell.draft.mode === "replace" &&
    typeof value === "number" &&
    !Number.isFinite(value)
  ) {
    return "blocked";
  }
  return resourceStage1ReviewValueIsPresent(value)
    ? "trusted"
    : cell.required
      ? "blocked"
      : "optional";
}

function resourceStage1ReviewCellBlockedReason(
  cell: ResourceStage1ReviewCellState,
): string {
  const value = resourceStage1ReviewDraftValue(cell);
  if (cell.kind === "classification") {
    const classificationValue =
      cell.draft.mode === "replace" ? cell.draft.replacement.trim() : value;
    const valid =
      typeof classificationValue === "string" &&
      cell.options?.some((option) => option.value === classificationValue) ===
        true;
    if (!valid) return "分类值无效";
  }
  if (cell.draft.mode === "exception" && !cell.required) {
    return "选填字段不能使用特批";
  }
  if (cell.draft.mode === "unresolved") return "必填内容待处理";
  if (
    cell.draft.mode === "replace" &&
    !parseResourceStage1DirectReplacement(cell.draft.replacement).ok
  ) {
    return cell.draft.replacement.trim() === ""
      ? "必填内容为空"
      : "填写格式无效";
  }
  if (
    cell.fieldId === "identity.translated_titles" &&
    resourceStage1ReviewValueIsPresent(value) &&
    !resourceStage1NameObjectValueIsValid(value, "translation_kind")
  ) {
    return "名称对象格式无效";
  }
  if (
    cell.fieldId === "identity.short_or_former_titles" &&
    resourceStage1ReviewValueIsPresent(value) &&
    !resourceStage1NameObjectValueIsValid(value, "name_kind")
  ) {
    return "名称对象格式无效";
  }
  if (
    cell.fieldContract?.json_object_contract !== null &&
    cell.fieldContract?.json_object_contract !== undefined &&
    resourceStage1ReviewValueIsPresent(value) &&
    !resourceStage1ObjectValueIsValid(value, cell.fieldContract)
  ) {
    return "JSON 字段结构或类型无效";
  }
  if (
    cell.draft.mode === "replace" &&
    typeof value === "number" &&
    !Number.isFinite(value)
  ) {
    return "数值类型无效";
  }
  if (cell.required && !resourceStage1ReviewValueIsPresent(value)) {
    return "必填内容为空";
  }
  return "内容待处理或无效";
}

export function resourceStage1ReviewCellLabel(
  cell: ResourceStage1ReviewCellState,
) {
  const tone = resourceStage1ReviewCellTone(cell);
  if (tone === "blocked") return resourceStage1ReviewCellBlockedReason(cell);
  if (tone === "uncertain") return "不确定，可批准";
  if (tone === "optional") return "暂无或已特批，可批准";
  return "确定，可批准";
}

function resourceStage1ReviewIdentityLabel(value: unknown, fallback: string) {
  if (typeof value === "string" && value.trim() !== "") return value;
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    return fallback;
  }
  const record = value as Record<string, unknown>;
  for (const key of ["standard_name", "official_name", "name", "title"]) {
    const candidate = record[key];
    if (typeof candidate === "string" && candidate.trim() !== "") {
      return candidate;
    }
  }
  return fallback;
}

function ResourceStage1ReviewCell({
  cell,
  busy,
  readOnly,
  onOpen,
  selected,
  onSelect,
}: Readonly<{
  cell: ResourceStage1ReviewCellTarget;
  busy: boolean;
  readOnly: boolean;
  onOpen: () => void;
  selected: boolean;
  onSelect: () => void;
}>) {
  const tone = resourceStage1ReviewCellTone(cell);
  const label = resourceStage1ReviewCellLabel(cell);
  const value = resourceStage1ReviewDraftValue(cell);
  const displayValue =
    cell.kind === "classification" && typeof value === "string"
      ? (cell.options?.find((option) => option.value === value)?.label ?? value)
      : value;
  return (
    <td
      className="resource-index-review__sheet-cell"
      data-review-cell-tone={tone}
      data-review-cell-selected={selected ? "true" : "false"}
      title={`${cell.displayName}：${label}；双击${readOnly ? "查看" : "编辑"}`}
      onDoubleClick={busy ? undefined : onOpen}
    >
      <button
        type="button"
        disabled={busy}
        onClick={onSelect}
        {...effectAttributes("press_feedback")}
      >
        {displayValue === null || displayValue === undefined
          ? tone === "blocked"
            ? "待填写"
            : "暂无"
          : formatResourcePipelineFieldValue(displayValue)}
      </button>
    </td>
  );
}

function ResourceStage1ReviewCellDialog({
  cell,
  busy,
  readOnly,
  onChange,
  onClose,
}: Readonly<{
  cell: ResourceStage1ReviewCellTarget;
  busy: boolean;
  readOnly: boolean;
  onChange: (draft: ResourceStage1DirectValueDraft) => void;
  onClose: () => void;
}>) {
  const [draft, setDraft] = useState(cell.draft);
  const objectQualifierKey =
    cell.fieldId === "identity.translated_titles"
      ? ("translation_kind" as const)
      : cell.fieldId === "identity.short_or_former_titles"
        ? ("name_kind" as const)
        : null;
  const objectContract = cell.fieldContract?.json_object_contract ?? null;
  const usesGenericObjectEditor =
    objectContract !== null && objectQualifierKey === null;
  const [objectRows, setObjectRows] = useState<ResourceStage1NameObjectRow[]>(
    () =>
      objectQualifierKey === null
        ? []
        : resourceStage1NameObjectRows(
            resourceStage1ReviewDraftValue(cell),
            objectQualifierKey,
          ),
  );
  const [genericObjectRows, setGenericObjectRows] = useState<
    ResourceStage1ObjectRow[]
  >(() =>
    usesGenericObjectEditor
      ? resourceStage1ObjectRows(resourceStage1ReviewDraftValue(cell))
      : [],
  );
  const objectRowIdSequence = useRef(objectRows.length);
  const [objectRowIds, setObjectRowIds] = useState(() =>
    objectRows.map((_, index) => `${cell.fieldId}:name-row:${index}`),
  );
  const genericObjectRowIdSequence = useRef(genericObjectRows.length);
  const [genericObjectRowIds, setGenericObjectRowIds] = useState(() =>
    genericObjectRows.map((_, index) => `${cell.fieldId}:object-row:${index}`),
  );
  const updateObjectRows = (
    update: (
      current: readonly ResourceStage1NameObjectRow[],
    ) => ResourceStage1NameObjectRow[],
  ) => {
    setObjectRows((current) => {
      const next = update(current);
      if (objectQualifierKey !== null) {
        setDraft({
          mode: "replace",
          replacement: JSON.stringify(
            resourceStage1NameObjectValue(next, objectQualifierKey),
          ),
        });
      }
      return next;
    });
  };
  const updateGenericObjectRows = (
    update: (
      current: readonly ResourceStage1ObjectRow[],
    ) => readonly ResourceStage1ObjectRow[],
  ) => {
    setGenericObjectRows((current) => {
      const next = [...update(current)];
      const replacementValue =
        cell.fieldContract?.cardinality === "single" ? (next[0] ?? {}) : next;
      setDraft({
        mode: "replace",
        replacement: JSON.stringify(replacementValue),
      });
      return next;
    });
  };
  const tone = resourceStage1ReviewCellTone({ ...cell, draft });
  const label = resourceStage1ReviewCellLabel({ ...cell, draft });
  return (
    <div className="resource-manager__modal-layer">
      <section
        className="resource-index-review__cell-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="resource-stage1-cell-dialog-title"
      >
        <header>
          <div>
            <strong id="resource-stage1-cell-dialog-title">
              {cell.displayName}
            </strong>
            <span>{cell.required ? "必填字段" : "选填字段"}</span>
          </div>
          <button
            type="button"
            aria-label={readOnly ? "关闭字段详情" : "关闭字段编辑"}
            onClick={onClose}
            {...effectAttributes("press_feedback")}
          >
            <X size={16} aria-hidden="true" />
          </button>
        </header>
        <fieldset
          className="resource-index-review__cell-dialog-body"
          disabled={readOnly}
          style={{ border: 0, margin: 0, minWidth: 0 }}
        >
          <p>{cell.explanation}</p>
          {cell.fillingRequirement.trim() === "" ? null : (
            <small>{cell.fillingRequirement}</small>
          )}
          {cell.kind === "classification" && cell.options !== undefined ? (
            <label>
              <span>分类</span>
              <select
                value={
                  draft.mode === "replace"
                    ? draft.replacement
                    : typeof cell.value === "string"
                      ? cell.value
                      : ""
                }
                onChange={(event) =>
                  setDraft({
                    mode: "replace",
                    replacement: event.currentTarget.value,
                  })
                }
              >
                <option value="">请选择分类</option>
                {cell.options.map((option) => (
                  <option key={option.value} value={option.value}>
                    {option.label}
                  </option>
                ))}
              </select>
            </label>
          ) : objectQualifierKey !== null ? (
            <section className="resource-index-review__object-rows">
              <header>
                <span>当前值</span>
                <button
                  type="button"
                  onClick={() => {
                    const rowId = `${cell.fieldId}:name-row:${objectRowIdSequence.current}`;
                    objectRowIdSequence.current += 1;
                    setObjectRowIds((current) => [...current, rowId]);
                    updateObjectRows((current) => [
                      ...current,
                      {
                        name: "",
                        language: "",
                        qualifier:
                          objectQualifierKey === "translation_kind"
                            ? "官方正式译名"
                            : "简称",
                      },
                    ]);
                  }}
                  {...effectAttributes("press_feedback")}
                >
                  <Plus size={14} aria-hidden="true" />
                  添加
                </button>
              </header>
              {objectRows.length === 0 ? (
                <span>暂无名称</span>
              ) : (
                objectRowIds.map((rowId, index) => {
                  const row = objectRows[index];
                  if (row === undefined) return null;
                  return (
                    <div key={rowId}>
                      <input
                        aria-label={`名称 ${index + 1}`}
                        placeholder="名称"
                        value={row.name}
                        onChange={(event) =>
                          updateObjectRows((current) =>
                            current.map((candidate, rowIndex) =>
                              rowIndex === index
                                ? {
                                    ...candidate,
                                    name: event.currentTarget.value,
                                  }
                                : candidate,
                            ),
                          )
                        }
                      />
                      <input
                        aria-label={`语言 ${index + 1}`}
                        placeholder="语言，如 zh-CN"
                        value={row.language}
                        onChange={(event) =>
                          updateObjectRows((current) =>
                            current.map((candidate, rowIndex) =>
                              rowIndex === index
                                ? {
                                    ...candidate,
                                    language: event.currentTarget.value,
                                  }
                                : candidate,
                            ),
                          )
                        }
                      />
                      <select
                        aria-label={`${objectQualifierKey === "translation_kind" ? "翻译性质" : "名称类型"} ${index + 1}`}
                        value={row.qualifier}
                        onChange={(event) =>
                          updateObjectRows((current) =>
                            current.map((candidate, rowIndex) =>
                              rowIndex === index
                                ? {
                                    ...candidate,
                                    qualifier: event.currentTarget.value,
                                  }
                                : candidate,
                            ),
                          )
                        }
                      >
                        {(objectQualifierKey === "translation_kind"
                          ? ["官方正式译名", "民间正式译名"]
                          : ["简称", "旧称"]
                        ).map((option) => (
                          <option key={option} value={option}>
                            {option}
                          </option>
                        ))}
                      </select>
                      <button
                        type="button"
                        title="删除此项"
                        aria-label={`删除名称 ${index + 1}`}
                        onClick={() => {
                          setObjectRowIds((current) =>
                            current.filter((_, rowIndex) => rowIndex !== index),
                          );
                          updateObjectRows((current) =>
                            current.filter((_, rowIndex) => rowIndex !== index),
                          );
                        }}
                        {...effectAttributes("press_feedback")}
                      >
                        <Trash2 size={14} aria-hidden="true" />
                      </button>
                    </div>
                  );
                })
              )}
            </section>
          ) : usesGenericObjectEditor && objectContract !== null ? (
            <section className="resource-index-review__object-rows resource-index-review__object-rows--dynamic">
              <header>
                <span>当前值</span>
                <button
                  type="button"
                  onClick={() => {
                    if (
                      cell.fieldContract?.cardinality === "single" &&
                      genericObjectRows.length > 0
                    ) {
                      return;
                    }
                    const rowId = `${cell.fieldId}:object-row:${genericObjectRowIdSequence.current}`;
                    genericObjectRowIdSequence.current += 1;
                    setGenericObjectRowIds((current) => [...current, rowId]);
                    updateGenericObjectRows((current) =>
                      cell.fieldContract?.cardinality === "single"
                        ? current.length === 0
                          ? [{}]
                          : current
                        : [...current, {}],
                    );
                  }}
                  disabled={
                    cell.fieldContract?.cardinality === "single" &&
                    genericObjectRows.length > 0
                  }
                  {...effectAttributes("press_feedback")}
                >
                  <Plus size={14} aria-hidden="true" />
                  添加
                </button>
              </header>
              {genericObjectRows.length === 0 ? (
                <span>暂无条目</span>
              ) : (
                genericObjectRowIds.map((rowId, rowIndex) => {
                  const row = genericObjectRows[rowIndex];
                  if (row === undefined) return null;
                  return (
                    <div
                      className="resource-index-review__object-row"
                      key={rowId}
                    >
                      {objectContract.properties.map((property) => {
                        const controlId = `${rowId}:${property.property_id}`;
                        return (
                          <label
                            key={property.property_id}
                            htmlFor={controlId}
                            title={property.explanation}
                          >
                            <span>
                              {property.display_name}
                              {property.minimum_values > 0 ? "（必填）" : ""}
                            </span>
                            {property.value_type === "boolean" ? (
                              <select
                                id={controlId}
                                aria-label={`${property.display_name} ${rowIndex + 1}`}
                                value={resourceStage1ObjectPropertyText(
                                  row,
                                  property,
                                )}
                                onChange={(event) =>
                                  updateGenericObjectRows((current) =>
                                    current.map((candidate, index) => {
                                      if (index !== rowIndex) return candidate;
                                      const next = { ...candidate };
                                      const value =
                                        resourceStage1ObjectPropertyValue(
                                          event.currentTarget.value,
                                          property,
                                        );
                                      if (value === undefined) {
                                        delete next[property.property_id];
                                      } else {
                                        next[property.property_id] = value;
                                      }
                                      return next;
                                    }),
                                  )
                                }
                              >
                                <option value="">未填写</option>
                                <option value="true">是</option>
                                <option value="false">否</option>
                              </select>
                            ) : (
                              <input
                                id={controlId}
                                aria-label={`${property.display_name} ${rowIndex + 1}`}
                                placeholder={property.filling_requirement}
                                inputMode={
                                  property.value_type === "integer" ||
                                  property.value_type === "decimal"
                                    ? "decimal"
                                    : undefined
                                }
                                value={resourceStage1ObjectPropertyText(
                                  row,
                                  property,
                                )}
                                onChange={(event) =>
                                  updateGenericObjectRows((current) =>
                                    current.map((candidate, index) => {
                                      if (index !== rowIndex) return candidate;
                                      const next = { ...candidate };
                                      const value =
                                        resourceStage1ObjectPropertyValue(
                                          event.currentTarget.value,
                                          property,
                                        );
                                      if (value === undefined) {
                                        delete next[property.property_id];
                                      } else {
                                        next[property.property_id] = value;
                                      }
                                      return next;
                                    }),
                                  )
                                }
                              />
                            )}
                          </label>
                        );
                      })}
                      <button
                        type="button"
                        title="删除此项"
                        aria-label={`删除条目 ${rowIndex + 1}`}
                        onClick={() => {
                          setGenericObjectRowIds((current) =>
                            current.filter((_, index) => index !== rowIndex),
                          );
                          updateGenericObjectRows((current) =>
                            current.filter((_, index) => index !== rowIndex),
                          );
                        }}
                        {...effectAttributes("press_feedback")}
                      >
                        <Trash2 size={14} aria-hidden="true" />
                      </button>
                    </div>
                  );
                })
              )}
            </section>
          ) : (
            <label>
              <span>当前值</span>
              <textarea
                value={
                  draft.mode === "replace"
                    ? draft.replacement
                    : resourceStage1DirectReplacementText(cell.value)
                }
                readOnly={draft.mode !== "replace"}
                aria-invalid={tone === "blocked" ? "true" : undefined}
                onChange={(event) =>
                  setDraft({
                    mode: "replace",
                    replacement: event.currentTarget.value,
                  })
                }
              />
            </label>
          )}
          <label>
            <span>审核判断</span>
            <select
              value={draft.mode}
              onChange={(event) => {
                const mode = event.currentTarget
                  .value as ResourceStage1DirectFieldMode;
                setDraft((current) => ({
                  ...current,
                  mode,
                  replacement:
                    mode === "replace" && objectQualifierKey !== null
                      ? JSON.stringify(
                          resourceStage1NameObjectValue(
                            objectRows,
                            objectQualifierKey,
                          ),
                        )
                      : mode === "replace" && usesGenericObjectEditor
                        ? JSON.stringify(
                            cell.fieldContract?.cardinality === "single"
                              ? (genericObjectRows[0] ?? {})
                              : genericObjectRows,
                          )
                        : mode === "replace" &&
                            current.replacement.trim() === ""
                          ? resourceStage1DirectReplacementText(cell.value)
                          : current.replacement,
                }));
              }}
            >
              {resourceStage1ReviewValueIsPresent(cell.value) ? (
                <option value="use_research">确定</option>
              ) : null}
              <option value="uncertain">不确定</option>
              {cell.kind === "classification" ? null : (
                <option value="not_available">暂无</option>
              )}
              {cell.required && cell.kind !== "classification" ? (
                <option value="exception">特批</option>
              ) : null}
              <option value="replace">人工修改</option>
              {draft.mode === "unresolved" ? (
                <option value="unresolved">待处理</option>
              ) : null}
            </select>
          </label>
          <div
            className="resource-index-review__cell-dialog-status"
            data-review-cell-tone={tone}
          >
            {label}
          </div>
          <section className="resource-index-review__cell-sources">
            <strong>临时审查来源</strong>
            {cell.sources.length === 0 ? (
              <span>LLM</span>
            ) : (
              cell.sources.map((source) => (
                <span key={`${source.locator}:${source.title}`}>
                  {source.title.trim() === "" ? "来源" : source.title}：
                  {source.locator}
                </span>
              ))
            )}
          </section>
        </fieldset>
        <footer>
          <button
            type="button"
            disabled={busy}
            onClick={onClose}
            {...effectAttributes("press_feedback")}
          >
            {readOnly ? "关闭" : "取消"}
          </button>
          <button
            type="button"
            disabled={busy || readOnly}
            onClick={() => {
              onChange(
                draft.mode !== "replace"
                  ? draft
                  : objectQualifierKey !== null
                    ? {
                        ...draft,
                        replacement: JSON.stringify(
                          resourceStage1NameObjectValue(
                            objectRows,
                            objectQualifierKey,
                          ),
                        ),
                      }
                    : usesGenericObjectEditor
                      ? {
                          ...draft,
                          replacement: JSON.stringify(
                            cell.fieldContract?.cardinality === "single"
                              ? (genericObjectRows[0] ?? {})
                              : genericObjectRows,
                          ),
                        }
                      : draft,
              );
              onClose();
            }}
            {...effectAttributes("press_feedback")}
          >
            确定
          </button>
        </footer>
      </section>
    </div>
  );
}

type ResourceStage1ReviewSheetEdit = Readonly<{
  projection: ResourceStage1ReviewProjectionView;
  unit: ResourceStage1ReviewUnitWithBinding;
  cell: ResourceStage1ReviewCellTarget;
}>;

function ResourceStage1DirectReviewSheet({
  reviews,
  directDraft,
  resourcePackageNamesByEntryId,
  busy,
  readOnly,
  onDirectDraftChange,
  onRejectPackage,
  onOpenStructure,
}: Readonly<{
  reviews: readonly ResourceStage1ReviewProjectionView[];
  directDraft: ResourceStage1DirectReviewDraft;
  resourcePackageNamesByEntryId: ReadonlyMap<string, string>;
  busy: boolean;
  readOnly: boolean;
  onDirectDraftChange: (
    projection: ResourceStage1ReviewProjectionView,
    unit: ResourceStage1ReviewUnitWithBinding,
    update: (
      current: ResourceStage1DirectUnitDraft,
    ) => ResourceStage1DirectUnitDraft,
  ) => void;
  onRejectPackage?: (entryId: string, packageName: string) => void;
  onOpenStructure?: (entryId: string) => void;
}>) {
  const [edit, setEdit] = useState<ResourceStage1ReviewSheetEdit | null>(null);
  const [selectedCellKey, setSelectedCellKey] = useState<string | null>(null);
  const originalTitleFieldIds = new Set([
    "identity.original_title",
    "fact.official_original_names",
  ]);
  const fieldColumns = resourceStage1DirectReviewFieldColumns(reviews);
  const additionalFieldColumns = fieldColumns.filter(
    (column) => !originalTitleFieldIds.has(column.fieldId),
  );
  const itemRows = reviews.flatMap((projection) =>
    projection.units.flatMap((unit) => {
      if (unit.fact.target.target_kind !== "item") return [];
      const binding = unit.review_binding;
      if (binding === null || binding === undefined) return [];
      const key = resourceStage1DirectDraftKey(projection, unit);
      const draft =
        directDraft.get(key) ??
        resourceStage1DirectDraftFromReviews([
          { ...projection, units: [unit] },
        ]).get(key);
      return draft === undefined ? [] : [{ projection, unit, draft, binding }];
    }),
  );
  const rowsByEntry = new Map<string, Array<(typeof itemRows)[number]>>();
  for (const row of itemRows) {
    const rows = rowsByEntry.get(row.binding.entry_id) ?? [];
    rows.push(row);
    rowsByEntry.set(row.binding.entry_id, rows);
  }
  const sheetPage = useResourceTablePages([...rowsByEntry.entries()], { countItems: ([, rows]) => rows.length });
  const cellFor = (
    row: (typeof itemRows)[number],
    kind: ResourceStage1ReviewCellKind,
    fieldId: string,
  ): ResourceStage1ReviewCellTarget | null => {
    if (kind === "identity") {
      const field = row.unit.fact.fields.find(
        (candidate) =>
          originalTitleFieldIds.has(candidate.field_id) &&
          row.projection.frozen_schema.field_contracts.some(
            (contract) => contract.field_id === candidate.field_id,
          ),
      );
      const contract =
        field === undefined
          ? undefined
          : row.projection.frozen_schema.field_contracts.find(
              (candidate) => candidate.field_id === field.field_id,
            );
      return {
        kind,
        fieldId: contract?.field_id ?? fieldId,
        displayName: contract?.display_name ?? "原名",
        explanation:
          contract?.explanation ?? "当前资源身份在原始语言中正式使用的名称。",
        fillingRequirement:
          contract?.filling_requirement ??
          "必填；不把目录名、译名、简称或旧称当作原名。",
        required: true,
        value:
          field?.candidate_value ?? row.unit.fact.target.identity_candidate,
        sources: field?.candidate_sources ?? [],
        draft:
          contract === undefined
            ? row.draft.identity
            : (row.draft.fields[contract.field_id] ?? {
                mode: "unresolved",
                replacement: "",
              }),
        ...(contract === undefined ? {} : { fieldContract: contract }),
      };
    }
    if (kind === "classification") {
      const selected = row.unit.fact.target.classification_id;
      const definition =
        row.projection.frozen_schema.classification_definitions.find(
          (candidate) => candidate.classification_id === selected,
        );
      return {
        kind,
        fieldId,
        displayName: "分类",
        explanation:
          definition?.explanation ?? "从当前动态分类管道中选择分类。",
        fillingRequirement: "必填；分类只来自当前分类管道。",
        required: true,
        value: selected,
        sources: [],
        draft: row.draft.classification,
        options: row.projection.frozen_schema.classification_definitions.map(
          (candidate) => ({
            value: candidate.classification_id,
            label: candidate.display_name,
          }),
        ),
      };
    }
    const contract = resourceStage1DirectReviewRowFieldContract(
      row.projection,
      row.unit,
      fieldId,
    );
    const field = row.unit.fact.fields.find(
      (candidate) => candidate.field_id === fieldId,
    );
    if (contract === null || field === undefined) return null;
    return {
      kind,
      fieldId,
      displayName: contract.display_name,
      explanation: contract.explanation,
      fillingRequirement: contract.filling_requirement,
      required: contract.minimum_values > 0,
      value: field.candidate_value,
      sources: field.candidate_sources,
      draft: row.draft.fields[fieldId] ?? {
        mode: "not_available",
        replacement: "",
      },
      fieldContract: contract,
    };
  };
  const updateCell = (
    target: ResourceStage1ReviewSheetEdit,
    nextDraft: ResourceStage1DirectValueDraft,
  ) => {
    onDirectDraftChange(target.projection, target.unit, (current) => {
      if (
        target.cell.kind === "identity" &&
        !originalTitleFieldIds.has(target.cell.fieldId)
      ) {
        return { ...current, identity: nextDraft };
      }
      if (target.cell.kind === "classification") {
        return { ...current, classification: nextDraft };
      }
      if (
        target.cell.kind === "field" &&
        resourceStage1DirectReviewRowFieldContract(
          target.projection,
          target.unit,
          target.cell.fieldId,
        ) === null
      ) {
        return current;
      }
      return {
        ...current,
        fields: { ...current.fields, [target.cell.fieldId]: nextDraft },
      };
    });
  };
  if (itemRows.length === 0) return null;
  return (
    <>
      <ResourceTable
        label="第一阶段资源审查表"
        viewportClassName="resource-index-review__sheet-wrap"
        className="resource-index-review__sheet"
        loading={busy}
        scrollKey={sheetPage.pageKey}
        pager={<WorkListPager {...sheetPage.pager} label="第一阶段资源审查表分页" />}
        columns={[
          ...resourceTableColumns([["资源包", 144, 92], ["资源项", 164, 104], ["逻辑属", 110, 62], ["原名", 150, 88]]),
          ...additionalFieldColumns.map((column) => ({
            id: `field-${column.fieldId}`, label: column.displayName, title: column.explanation, width: 166, min: 106,
          })),
          ...resourceTableColumns([["分类", 118, 80]]),
        ]}
      >
            <tbody>
              {sheetPage.rows.flatMap(([entryId, rows]) =>
                rows.map((row, rowIndex) => {
                  const identityCell = cellFor(row, "identity", "identity");
                  const classificationCell = cellFor(
                    row,
                    "classification",
                    "classification",
                  );
                  if (identityCell === null || classificationCell === null) {
                    return null;
                  }
                  const allCells = [
                    identityCell,
                    ...additionalFieldColumns
                      .map((column) => cellFor(row, "field", column.fieldId))
                      .filter(
                        (cell): cell is ResourceStage1ReviewCellTarget =>
                          cell !== null,
                      ),
                    classificationCell,
                  ].filter(
                    (cell): cell is ResourceStage1ReviewCellTarget =>
                      cell !== null,
                  );
                  const blocked = allCells.some(
                    (cell) => resourceStage1ReviewCellTone(cell) === "blocked",
                  );
                  const packageName =
                    resourcePackageNamesByEntryId.get(entryId) ?? entryId;
                  const rowKey = resourceStage1DirectDraftKey(
                    row.projection,
                    row.unit,
                  );
                  const cellProps = (cell: ResourceStage1ReviewCellTarget) => ({
                    selected: selectedCellKey === `${rowKey}:${cell.fieldId}`,
                    onSelect: () =>
                      setSelectedCellKey(`${rowKey}:${cell.fieldId}`),
                    onOpen: () => setEdit({ ...row, cell }),
                  });
                  return (
                    <tr
                      key={rowKey}
                      className={
                        blocked
                          ? "resource-index-review__sheet-row--blocked"
                          : undefined
                      }
                      data-stage1-review-entry-id={entryId}
                    >
                      {rowIndex === 0 ? (
                        <th
                          className="resource-index-review__sheet-package"
                          scope="rowgroup"
                          rowSpan={rows.length}
                        >
                          <strong>{packageName}</strong>
                          <button
                            type="button"
                            className="resource-index-review__reject-package"
                            title={`否决 ${packageName} 的本轮第一阶段候选`}
                            aria-label={`否决资源包 ${packageName}`}
                            disabled={busy || readOnly || onRejectPackage === undefined}
                            onClick={() =>
                              onRejectPackage?.(entryId, packageName)
                            }
                            {...effectAttributes("press_feedback")}
                          >
                            <Ban size={15} aria-hidden="true" />
                          </button>
                          <button
                            type="button"
                            className="resource-index-review__open-structure"
                            title={`${readOnly ? "查看" : "调整"} ${packageName} 的资源结构`}
                            aria-label={`${readOnly ? "查看" : "调整"}资源包 ${packageName} 的结构`}
                            disabled={busy || onOpenStructure === undefined}
                            onClick={() => onOpenStructure?.(entryId)}
                            {...effectAttributes("press_feedback")}
                          >
                            <FolderTree size={15} aria-hidden="true" />
                          </button>
                        </th>
                      ) : null}
                      <th scope="row">
                        {resourceStage1ReviewIdentityLabel(
                          row.unit.fact.target.identity_candidate,
                          row.unit.boundary.mechanical_label,
                        )}
                      </th>
                      <td>{row.unit.boundary.containing_group ?? "根目录"}</td>
                      <ResourceStage1ReviewCell
                        cell={identityCell}
                        busy={busy}
                        readOnly={readOnly}
                        {...cellProps(identityCell)}
                      />
                      {additionalFieldColumns.map((column) => {
                        const cell = cellFor(row, "field", column.fieldId);
                        if (cell === null) {
                          return (
                            <td
                              key={column.fieldId}
                              data-stage1-review-cell="not-applicable"
                              title="当前资源项的冻结字段模式未定义此字段"
                            >
                              不适用
                            </td>
                          );
                        }
                        return (
                          <ResourceStage1ReviewCell
                            key={column.fieldId}
                            cell={cell}
                            busy={busy}
                            readOnly={readOnly}
                            {...cellProps(cell)}
                          />
                        );
                      })}
                      <ResourceStage1ReviewCell
                        cell={classificationCell}
                        busy={busy}
                        readOnly={readOnly}
                        {...cellProps(classificationCell)}
                      />
                    </tr>
                  );
                }),
              )}
            </tbody>
      </ResourceTable>
      {edit === null ? null : (
        <ResourceStage1ReviewCellDialog
          cell={edit.cell}
          busy={busy}
          readOnly={readOnly}
          onChange={(draft) => updateCell(edit, draft)}
          onClose={() => setEdit(null)}
        />
      )}
    </>
  );
}

export function ResourceIndexReviewPage({
  stage,
  unifiedReviewPage = null,
  units,
  directReviews = [],
  structureReviews = [],
  invalidEntries = [],
  resourcePackageNamesByEntryId = new Map(),
  queueAvailable = true,
  draft,
  directDraft = new Map(),
  busy,
  error,
  notice,
  readOnly = false,
  rerunDisabledReason,
  refillActive = false,
  refillCancelling = false,
  onStageChange,
  onBack,
  onView,
  onClassificationDraftChange,
  onFieldDraftChange,
  onDirectDraftChange = () => undefined,
  onRerun,
  onCancelRefill,
  onQuarantineInvalid = () => undefined,
  onRejectPackageCandidates,
  onOpenStructure,
  onSubmitDraft,
}: Readonly<{
  stage: ResourceIndexReviewStage;
  unifiedReviewPage?: ReactNode;
  units: readonly ResourceIndexReviewUnitView[];
  directReviews?: readonly ResourceStage1ReviewProjectionView[];
  structureReviews?: readonly ResourceStage1StructureReviewProjectionView[];
  invalidEntries?: readonly ResourceReviewInvalidEntry[];
  resourcePackageNamesByEntryId?: ReadonlyMap<string, string>;
  queueAvailable?: boolean;
  draft: ResourceReviewDraft;
  directDraft?: ResourceStage1DirectReviewDraft;
  structureDraft?: ResourceStage1StructureReviewDraft;
  busy: boolean;
  error: string | null;
  notice: string | null;
  readOnly?: boolean;
  rerunDisabledReason: string | null;
  refillActive?: boolean;
  refillCancelling?: boolean;
  onStageChange: (stage: ResourceIndexReviewStage) => void;
  onBack: () => void;
  onView: (unitId: string, entryId: string, itemId: string | null) => void;
  onClassificationDraftChange: (
    unit: ResourceIndexReviewFactUnitView,
    itemId: string,
    classificationId: string | null,
  ) => void;
  onFieldDraftChange: (
    unit: ResourceIndexReviewFactUnitView,
    itemId: string | null,
    fieldId: string,
    fieldDraft: ResourceReviewFieldDraft,
  ) => void;
  onDirectDraftChange?: (
    projection: ResourceStage1ReviewProjectionView,
    unit: ResourceStage1ReviewUnitWithBinding,
    update: (
      current: ResourceStage1DirectUnitDraft,
    ) => ResourceStage1DirectUnitDraft,
  ) => void;
  onStructureDraftChange?: (
    projection: ResourceStage1StructureReviewProjectionView,
    update: (
      current: ResourceStage1StructureReviewDraftItem,
    ) => ResourceStage1StructureReviewDraftItem,
  ) => void;
  onRerun?: () => void;
  onCancelRefill?: () => void;
  onQuarantineInvalid?: (entry: ResourceReviewInvalidEntry) => void;
  onRejectPackageCandidates?: (entryId: string) => void | Promise<void>;
  onOpenStructure?: (
    target: string | ResourceStage1StructureReviewProjectionView,
  ) => void;
  onSubmitDraft: () => void;
}>) {
  const [boundaryDetail, setBoundaryDetail] = useState<Readonly<{
    unit: ResourceIndexReviewBoundaryUnitView;
    review: ResourceIndexBoundaryReviewEntry;
  }> | null>(null);
  const [rejectPackage, setRejectPackage] = useState<Readonly<{
    entryId: string;
    packageName: string;
  }> | null>(null);
  const rows = units.flatMap<ResourceIndexReviewTableRow>((unit) => {
    if (unit.kind === "boundary") {
      return unit.review_entries.map((review, index) => ({
        kind: "boundary" as const,
        unit,
        review,
        rowIndex: index,
        rowCount: unit.review_entries.length,
        requiresInput: true,
      }));
    }
    const resource = resourceIndexReviewFactResource(unit, undefined);
    const unitHeld = resourceIndexReviewFactUnitRequiresInput(unit, draft);
    const unitItems = unit.items.filter(
      (item) =>
        unit.review_unit.item_ids.includes(item.item_id) &&
        !(
          unit.review_unit.containing_group === null &&
          unit.review_draft?.review_acknowledgements?.confirmed_standalone_item_ids.includes(
            item.item_id,
          )
        ),
    );
    const hasPackageFacts =
      resourceIndexReviewFactUnitHasPackageFacts(unit) &&
      unit.review_draft?.review_acknowledgements?.package_facts_confirmed !==
        true;
    const rowCount = unitItems.length + (hasPackageFacts ? 1 : 0);
    const relations = unitItems.map(resourceItemContainmentLabel);
    const relationSpans = relationRowSpans(relations);
    const packageRows: ResourceIndexReviewTablePackageFactRow[] =
      hasPackageFacts
        ? [
            {
              kind: "package_fact",
              unit,
              resource,
              rowIndex: 0,
              rowCount,
              facts: resourceIndexReviewFieldSummaries(
                unit,
                null,
                draft.get(
                  resourceReviewDraftKey(unit.entry_id, null, unit.unit_id),
                ),
              ),
              requiresInput: resourceManagerReviewRowRequiresInputWithDraft(
                resource,
                null,
                draft.get(
                  resourceReviewDraftKey(unit.entry_id, null, unit.unit_id),
                ),
              ),
              unitHeld,
            },
          ]
        : [];
    const itemRows: ResourceIndexReviewTableFactRow[] = unitItems.map(
      (item, index) => {
        const itemDraft = draft.get(
          resourceReviewDraftKey(unit.entry_id, item.item_id, unit.unit_id),
        );
        const classificationFact =
          unit.fact_snapshot.classifications.find(
            (candidate) => candidate.item_id === item.item_id,
          ) ?? null;
        const classificationValue =
          classificationFact === null
            ? null
            : (classificationFact.human_override ??
              classificationFact.generated);
        const classification =
          itemDraft?.classificationTouched === true
            ? itemDraft.classificationId
            : (classificationValue?.classification_id ?? null);
        return {
          kind: "fact" as const,
          unit,
          resource,
          item,
          identity: resourceItemIdentityWithReviewDraft(
            resource,
            item,
            itemDraft,
          ),
          rowIndex: index + packageRows.length,
          rowCount,
          containment: relations[index] ?? "资源包",
          containmentRowSpan: relationSpans[index] ?? 1,
          facts: resourceIndexReviewFieldSummaries(
            unit,
            item.item_id,
            itemDraft,
          ),
          classification,
          legacyClassification:
            classification !== null &&
            !(
              unit.frozen_schema?.classification_options.some(
                (option) => option.classification_id === classification,
              ) ?? false
            ),
          requiresInput: resourceManagerReviewRowRequiresInputWithDraft(
            resource,
            item.item_id,
            itemDraft,
          ),
          unitHeld,
        };
      },
    );
    return [...packageRows, ...itemRows];
  });
  const readyUnitCount = resourceIndexReviewSaveDecisions(units, draft).length;
  const savableUnitCount = resourceIndexReviewSavableUnitCount(units, draft);
  const directUnitCount = directReviews.reduce(
    (total, projection) =>
      total +
      projection.units.filter((unit) => unit.fact.target.target_kind === "item")
        .length,
    0,
  );
  const directSaveDecisions = resourceStage1DirectSaveDecisions(
    directReviews,
    directDraft,
  ).filter((decision) =>
    directReviews.some((projection) =>
      projection.units.some(
        (unit) =>
          unit.fact.target.target_kind === "item" &&
          unit.review_binding?.entry_id === decision.entry_id &&
          unit.review_binding.unit_id === decision.unit_id,
      ),
    ),
  );
  const directSavableUnitCount = directSaveDecisions.length;
  const directApprovalReadyCount = directSaveDecisions.filter(
    resourceStage1DirectDecisionIsApprovalReady,
  ).length;
  const directCompleteDecisionCount = directSaveDecisions.filter(
    resourceStage1DirectDecisionIsComplete,
  ).length;
  const directExcludedDecisionCount =
    directCompleteDecisionCount - directApprovalReadyCount;
  const directIssueUnitCount = directReviews.reduce(
    (count, projection) =>
      count +
      projection.units
        .filter((unit) => unit.fact.target.target_kind === "item")
        .reduce((unitCount, unit) => {
          const key = resourceStage1DirectDraftKey(projection, unit);
          const unitDraft =
            directDraft.get(key) ??
            resourceStage1DirectDraftFromReviews([
              { ...projection, units: [unit] },
            ]).get(key);
          return (
            unitCount +
            Number(
              unitDraft !== undefined &&
                resourceStage1DirectUnitIssueCount(unit, unitDraft) > 0,
            )
          );
        }, 0),
    0,
  );
  const structureSavableUnitCount = 0;
  const directReviewUnitCount = directUnitCount + structureReviews.length;
  const directReviewSavableUnitCount =
    directSavableUnitCount + structureSavableUnitCount;
  const totalSavableUnitCount = savableUnitCount + directReviewSavableUnitCount;
  const hasRequiredRows =
    rows.some((row) => row.requiresInput) ||
    directCompleteDecisionCount < directUnitCount ||
    structureReviews.length > 0;
  return (
    <section
      className="system-surface resource-index-review"
      aria-labelledby="resource-index-review-title"
    >
      <div className="resource-index-review__table-page resource-table-page">
      <header className="resource-index-subpage__header">
        <button
          type="button"
          title="返回资源管理器"
          aria-label="返回资源管理器"
          onClick={onBack}
          {...effectAttributes("press_feedback")}
        >
          <ArrowLeft size={17} aria-hidden="true" />
        </button>
        <div>
          <ClipboardCheck size={19} aria-hidden="true" />
          <h1 id="resource-index-review-title">资源审查</h1>
        </div>
      </header>
      <ResourceManagerFeedback error={error} notice={notice} />

      <ResourceIndexStageNavigation
        stage={stage}
        label="资源审查阶段"
        surface="review"
        onStageChange={(nextStage) => {
          if (nextStage !== "knowledge") onStageChange(nextStage);
        }}
      />

      {stage !== "facts" ? (
        (unifiedReviewPage ?? (
          <ResourceIndexStageUnavailablePanel stage={stage} surface="review" />
        ))
      ) : (
        <>
          <div className="resource-index-review__toolbar">
            <section
              className="resource-index-review__legend"
              aria-label="审查状态图例"
            >
              <span data-tone="ready">
                <ClipboardCheck size={13} aria-hidden="true" />
                可提交
              </span>
              <span data-tone="required">
                <AlertTriangle size={13} aria-hidden="true" />
                需要人工确认
              </span>
              <span data-tone="denied">
                <Ban size={13} aria-hidden="true" />
                已排除且不发布
              </span>
              <small>状态同时使用文字、图标和边框，不只依赖颜色</small>
            </section>
            <button
              type="button"
              disabled={
                refillActive
                  ? readOnly || refillCancelling || onCancelRefill === undefined
                  : readOnly || busy || rerunDisabledReason !== null || onRerun === undefined
              }
              title={
                refillActive
                  ? "终止当前 AI 填写并释放模型资源"
                  : (rerunDisabledReason ??
                    "按审核队列顺序由 AI 重新填写本阶段现有条目")
              }
              onClick={refillActive ? onCancelRefill : onRerun}
              {...effectAttributes("press_feedback")}
            >
              {refillCancelling ? (
                <LoaderCircle
                  className="resource-manager__spin"
                  size={16}
                  aria-hidden="true"
                />
              ) : refillActive ? (
                <X size={16} aria-hidden="true" />
              ) : (
                <RefreshCw size={16} aria-hidden="true" />
              )}
              {refillActive ? "取消 AI 填写" : "AI 重新填写本阶段"}
            </button>
            {onRerun === undefined && rerunDisabledReason !== null ? (
              <span className="resource-manager__workflow-status">
                {rerunDisabledReason}
              </span>
            ) : null}
          </div>
          <ResourceStage1DirectReviewSheet
            reviews={directReviews}
            directDraft={directDraft}
            resourcePackageNamesByEntryId={resourcePackageNamesByEntryId}
            busy={busy}
            readOnly={readOnly}
            onDirectDraftChange={onDirectDraftChange}
            {...(onRejectPackageCandidates === undefined
              ? {}
              : {
                  onRejectPackage: (entryId, packageName) =>
                    setRejectPackage({ entryId, packageName }),
                })}
            {...(onOpenStructure === undefined ? {} : { onOpenStructure })}
          />
          <ul
            className="resource-index-review__record-list"
            aria-label="第一阶段资源审查列表"
          >
            {rows.length === 0 &&
            directReviewUnitCount === 0 &&
            invalidEntries.length === 0 ? (
              <li
                className="resource-index-review__empty"
                role={queueAvailable ? "status" : "alert"}
              >
                {queueAvailable
                  ? "事实索引审查表已清空"
                  : "资源审查队列当前不可用；恢复前不会视为审核完成"}
              </li>
            ) : (
              <>
                {invalidEntries.map((entry) => {
                  const quarantineBlocked =
                    resourceReviewQuarantineBlockedReason(entry) !== null;
                  return (
                    <li
                      key={entry.invalid_id}
                      className="resource-index-review__invalid-record"
                      data-review-invalid="true"
                    >
                      <div>
                        <AlertTriangle size={17} aria-hidden="true" />
                        <strong>系统诊断记录</strong>
                        <span>
                          {entry.record_label ??
                            entry.entry_id ??
                            "来源不可识别"}{" "}
                          · R{entry.expected_revision}
                        </span>
                      </div>
                      <p>
                        {quarantineBlocked
                          ? "发布状态未确定；该系统记录不计作资源包或资源项错误，必须保留并对账"
                          : `${entry.diagnostic_code}；无法安全归属到具体资源项`}
                      </p>
                      <button
                        type="button"
                        title={
                          quarantineBlocked
                            ? "发布状态未确定，禁止隔离"
                            : "从活动审核队列隔离"
                        }
                        disabled={busy || readOnly || quarantineBlocked}
                        onClick={() => onQuarantineInvalid(entry)}
                        {...effectAttributes("press_feedback")}
                      >
                        <Ban size={15} aria-hidden="true" />
                        从活动队列隔离
                      </button>
                    </li>
                  );
                })}
                {directUnitCount === 0
                  ? structureReviews.map((projection) => (
                      <ResourceStage1StructureReviewRecord
                        key={resourceStage1StructureDraftKey(projection)}
                        projection={projection}
                        busy={busy}
                        {...(onOpenStructure === undefined
                          ? {}
                          : { onOpenStructure })}
                      />
                    ))
                  : null}
                {rows.map((row) =>
                  row.kind === "boundary" ? (
                    <ResourceIndexReviewBoundaryRecord
                      key={`${row.unit.unit_id}:${row.review.review_id}`}
                      row={row}
                      busy={busy}
                      onView={() =>
                        setBoundaryDetail({
                          unit: row.unit,
                          review: row.review,
                        })
                      }
                      {...(onOpenStructure === undefined
                        ? {}
                        : {
                            onOpenStructure: () =>
                              onOpenStructure(row.unit.entry_id),
                          })}
                    />
                  ) : directReviewUnitCount === 0 ? (
                    <ResourceIndexReviewFactRecord
                      key={
                        row.kind === "package_fact"
                          ? `${row.unit.unit_id}:package`
                          : `${row.unit.unit_id}:${row.item.item_id}`
                      }
                      row={row}
                      busy={busy}
                      readOnly={readOnly}
                      onClassificationDraftChange={onClassificationDraftChange}
                      onFieldDraftChange={onFieldDraftChange}
                      onView={onView}
                    />
                  ) : null,
                )}
              </>
            )}
          </ul>
          <footer className="resource-index-review__footer">
            {readOnly ? (
              <span>既有审核记录只读</span>
            ) : (
              <span>
                {totalSavableUnitCount} 个审核单元的草稿可保存
                {directReviewUnitCount > 0
                  ? `；第一阶段直写 ${directApprovalReadyCount}/${directReviewUnitCount} 个具备通过条件`
                  : ""}
                {directExcludedDecisionCount > 0
                  ? `；${directExcludedDecisionCount} 个直写单元已作终态排除决定`
                  : ""}
                {directIssueUnitCount > 0
                  ? `；${directIssueUnitCount} 个资源包或资源项含待修字段`
                  : ""}
                {readyUnitCount > 0 ? `；${readyUnitCount} 个可完整通过` : ""}
                {hasRequiredRows ? "；未完成单元继续保留" : ""}
              </span>
            )}
            <button
              type="button"
              disabled={busy || readOnly || totalSavableUnitCount === 0}
              title={readOnly ? RESOURCE_FACT_INDEX_DISABLED_REASON : undefined}
              onClick={readOnly ? undefined : onSubmitDraft}
              {...effectAttributes("press_feedback")}
            >
              {busy ? (
                <LoaderCircle
                  className="resource-manager__spinner"
                  size={16}
                  aria-hidden="true"
                />
              ) : (
                <Save size={16} aria-hidden="true" />
              )}
              保存审核结果
            </button>
          </footer>
        </>
      )}
      </div>
      {boundaryDetail === null ? null : (
        <ResourceBoundaryReviewDetailDialog
          unit={boundaryDetail.unit}
          review={boundaryDetail.review}
          onClose={() => setBoundaryDetail(null)}
        />
      )}
      {rejectPackage === null ? null : (
        <div className="resource-manager__modal-layer">
          <section
            className="resource-index-review__reject-dialog"
            role="alertdialog"
            aria-modal="true"
            aria-labelledby="resource-stage1-reject-title"
          >
            <header>
              <div>
                <Ban size={18} aria-hidden="true" />
                <strong id="resource-stage1-reject-title">
                  否决整个资源包的本轮候选
                </strong>
              </div>
              <button
                type="button"
                aria-label="关闭否决确认"
                disabled={busy}
                onClick={() => setRejectPackage(null)}
                {...effectAttributes("press_feedback")}
              >
                <X size={16} aria-hidden="true" />
              </button>
            </header>
            <p>
              将清除“{rejectPackage.packageName}”本轮第一阶段临时候选和任务。
              正式索引、源文件和资源结构不会被删除。
            </p>
            <footer>
              <button
                type="button"
                disabled={busy}
                onClick={() => setRejectPackage(null)}
                {...effectAttributes("press_feedback")}
              >
                取消
              </button>
              <button
                type="button"
                className="resource-index-review__reject-confirm"
                disabled={busy || readOnly || onRejectPackageCandidates === undefined}
                onClick={() => {
                  const entryId = rejectPackage.entryId;
                  setRejectPackage(null);
                  void onRejectPackageCandidates?.(entryId);
                }}
                {...effectAttributes("press_feedback")}
              >
                <Ban size={15} aria-hidden="true" />
                确认否决
              </button>
            </footer>
          </section>
        </div>
      )}
    </section>
  );
}

export function ResourceIndexConfirmationDialog({
  action,
  resourceCount,
  busy,
  onClose,
  onConfirm,
}: Readonly<{
  action: "automatic" | "start_selected";
  resourceCount: number;
  busy: boolean;
  onClose: () => void;
  onConfirm: () => void;
}>) {
  return (
    <div className="resource-manager__modal-layer">
      <section
        className="resource-manager__update-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="resource-index-confirm-title"
      >
        <header>
          <div>
            <ListRestart size={18} aria-hidden="true" />
            <h2 id="resource-index-confirm-title">确认开始索引</h2>
          </div>
          <button
            type="button"
            title="关闭"
            aria-label="关闭"
            disabled={busy}
            onClick={onClose}
            {...effectAttributes("press_feedback")}
          >
            <X size={17} aria-hidden="true" />
          </button>
        </header>
        <div className="resource-manager__confirmation-copy">
          <strong>{INDEX_CONFIRMATION_WARNING}</strong>
        </div>
        <footer>
          <span>
            {action === "automatic"
              ? `${resourceCount} 个待处理资源包`
              : `${resourceCount} 个已选资源包`}
          </span>
          <button
            type="button"
            disabled={busy}
            onClick={onConfirm}
            {...effectAttributes("press_feedback")}
          >
            {busy ? (
              <LoaderCircle
                className="resource-manager__spinner"
                size={16}
                aria-hidden="true"
              />
            ) : (
              <ListRestart size={16} aria-hidden="true" />
            )}
            确认执行
          </button>
        </footer>
      </section>
    </div>
  );
}

export function ResourceRemoveMissingDialog({
  resourceCount,
  busy,
  onClose,
  onConfirm,
}: Readonly<{
  resourceCount: number;
  busy: boolean;
  onClose: () => void;
  onConfirm: () => void;
}>) {
  return (
    <div className="resource-manager__modal-layer">
      <section
        className="resource-manager__update-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="resource-remove-missing-title"
      >
        <header>
          <div>
            <Trash2 size={18} aria-hidden="true" />
            <h2 id="resource-remove-missing-title">删除缺失记录</h2>
          </div>
          <button
            type="button"
            title="关闭"
            aria-label="关闭"
            disabled={busy}
            onClick={onClose}
            {...effectAttributes("press_feedback")}
          >
            <X size={17} aria-hidden="true" />
          </button>
        </header>
        <div className="resource-manager__confirmation-copy">
          <strong>将从易辰资源目录删除 {resourceCount} 条文件缺失记录。</strong>
          <span>不会删除磁盘目录、资源凭证、资源文件或历史索引任务。</span>
        </div>
        <footer>
          <button
            type="button"
            disabled={busy}
            onClick={onClose}
            {...effectAttributes("press_feedback")}
          >
            取消
          </button>
          <button
            type="button"
            disabled={busy || resourceCount === 0}
            onClick={onConfirm}
            {...effectAttributes("press_feedback")}
          >
            {busy ? (
              <LoaderCircle
                className="resource-manager__spinner"
                size={16}
                aria-hidden="true"
              />
            ) : (
              <Trash2 size={16} aria-hidden="true" />
            )}
            确认删除记录
          </button>
        </footer>
      </section>
    </div>
  );
}

export function ResourceInvalidCredentialDialog({
  action,
  busy,
  onClose,
  onConfirm,
}: Readonly<{
  action: "delete" | "replace_empty";
  busy: boolean;
  onClose: () => void;
  onConfirm: () => void;
}>) {
  const deleting = action === "delete";
  return (
    <div className="resource-manager__modal-layer">
      <section
        className="resource-manager__update-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="resource-invalid-credential-title"
      >
        <header>
          <div>
            {deleting ? (
              <Trash2 size={18} aria-hidden="true" />
            ) : (
              <ListRestart size={18} aria-hidden="true" />
            )}
            <h2 id="resource-invalid-credential-title">
              {deleting ? "删除错误凭证" : "覆写错误凭证"}
            </h2>
          </div>
          <button
            type="button"
            title="关闭"
            aria-label="关闭"
            disabled={busy}
            onClick={onClose}
            {...effectAttributes("press_feedback")}
          >
            <X size={17} aria-hidden="true" />
          </button>
        </header>
        <div className="resource-manager__confirmation-copy">
          <strong>
            {deleting
              ? "将只删除所选错误凭证文件及其资源目录记录。"
              : "将保留资源身份，并把所选错误文件替换为全新空白凭证。"}
          </strong>
          <span>
            {deleting
              ? "资源文件夹中的其他文件不会被删除；该操作不能撤销。"
              : "旧凭证中的索引内容不会尝试修复或继承，随后必须重新索引。"}
          </span>
        </div>
        <footer>
          <button
            type="button"
            disabled={busy}
            onClick={onClose}
            {...effectAttributes("press_feedback")}
          >
            取消
          </button>
          <button
            type="button"
            disabled={busy}
            onClick={onConfirm}
            {...effectAttributes("press_feedback")}
          >
            {busy ? (
              <LoaderCircle
                className="resource-manager__spinner"
                size={16}
                aria-hidden="true"
              />
            ) : deleting ? (
              <Trash2 size={16} aria-hidden="true" />
            ) : (
              <ListRestart size={16} aria-hidden="true" />
            )}
            {deleting ? "确认删除" : "确认覆写"}
          </button>
        </footer>
      </section>
    </div>
  );
}

export function ResourceCredentialTutorialDialog({
  busy,
  onClose,
  onConfirm,
}: Readonly<{
  busy: boolean;
  onClose: () => void;
  onConfirm: () => void;
}>) {
  return (
    <div className="resource-manager__modal-layer">
      <section
        className="resource-manager__update-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="resource-credential-title"
      >
        <header>
          <div>
            <FileKey2 size={18} aria-hidden="true" />
            <h2 id="resource-credential-title">获取资源凭证</h2>
          </div>
          <button
            type="button"
            title="关闭"
            aria-label="关闭"
            disabled={busy}
            onClick={onClose}
            {...effectAttributes("press_feedback")}
          >
            <X size={17} aria-hidden="true" />
          </button>
        </header>
        <div className="resource-manager__confirmation-copy">
          <strong>空白资源凭证模板用于引入资源文件夹。</strong>
          <span>
            请将空白模板复制到目标资源文件夹，再用“引入新资源”选择该文件夹。首次扫描会为副本领取资源 ID，并使用短文件名（例如 1.ycr）。模板可重复复制，不需要修改内容或移走原件。
          </span>
        </div>
        <footer>
          <span>每份模板副本在首次引入时领取独立身份</span>
          <button
            type="button"
            disabled={busy}
            onClick={onConfirm}
            {...effectAttributes("press_feedback")}
          >
            <FileKey2 size={16} aria-hidden="true" />
            确认并打开文件夹
          </button>
        </footer>
      </section>
    </div>
  );
}

const customFieldFormatLabels: Record<ResourceIndexCustomFieldFormat, string> =
  {
    paragraph: "段落",
    single_term: "单个词",
    term_list: "多个自由词",
    single_choice: "单选固定词",
    multi_choice: "多选固定词",
  };

export function IndexSchemeDialog({
  scheme,
  busy,
  onClose,
  onSave,
}: Readonly<{
  scheme: ResourceIndexScheme;
  busy: boolean;
  onClose: () => void;
  onSave: (
    fields: ResourceIndexCustomFieldDefinition[],
    profileId: string,
    defaultMaxOutputTokens: number,
  ) => void;
}>) {
  const [profileId, setProfileId] = useState(scheme.profile_id);
  const [defaultMaxOutputTokens, setDefaultMaxOutputTokens] = useState(
    scheme.default_max_output_tokens,
  );
  const [fields, setFields] = useState<ResourceIndexCustomFieldDefinition[]>(
    () =>
      scheme.custom_fields.map((field) => ({
        ...field,
        explanation: field.explanation ?? "",
      })),
  );
  const validationErrors = validateResourceIndexCustomFields(
    fields,
    scheme.system_fields.map((field) => field.field_id),
  );
  const tokenLimitValid =
    Number.isInteger(defaultMaxOutputTokens) &&
    defaultMaxOutputTokens >= 256 &&
    defaultMaxOutputTokens <= 1_048_576;

  function updateField(
    index: number,
    update: (field: ResourceIndexCustomFieldDefinition) => void,
  ) {
    setFields((current) =>
      current.map((field, fieldIndex) => {
        if (fieldIndex !== index) return field;
        const next = { ...field, options: [...field.options] };
        update(next);
        return next;
      }),
    );
  }

  function addField() {
    setFields((current) => [
      ...current,
      createResourceIndexCustomField(current),
    ]);
  }

  return (
    <div className="resource-manager__modal-layer">
      <section
        className="resource-manager__scheme-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="resource-index-scheme-title"
      >
        <header>
          <div>
            <Settings2 size={18} aria-hidden="true" />
            <div>
              <h2 id="resource-index-scheme-title">当前索引方案</h2>
              <span>修订 {scheme.revision}</span>
            </div>
          </div>
          <button
            type="button"
            title="关闭"
            aria-label="关闭"
            disabled={busy}
            onClick={onClose}
            {...effectAttributes("press_feedback")}
          >
            <X size={17} aria-hidden="true" />
          </button>
        </header>
        <div className="resource-manager__scheme-content">
          <section>
            <h3>索引深度</h3>
            <fieldset
              className="resource-manager__profile-selector"
              aria-label="索引深度"
              disabled={busy}
            >
              {[
                ["quick", "快速", "普通使用，优先速度与基础检索信息"],
                ["study", "学习", "补充主题、摘要与引用入口"],
                ["research", "研究", "补充来源、争议与长篇综述"],
              ].map(([value, label, description]) => (
                <label key={value}>
                  <input
                    type="radio"
                    name="resource-index-profile"
                    value={value}
                    checked={profileId === value}
                    onChange={(event) =>
                      setProfileId(event.currentTarget.value)
                    }
                  />
                  <strong>{label}</strong>
                  <span>{description}</span>
                </label>
              ))}
            </fieldset>
            <label className="resource-manager__token-limit">
              <span>单次模型输出上限（Token）</span>
              <input
                type="number"
                min={256}
                max={1_048_576}
                step={256}
                value={defaultMaxOutputTokens}
                disabled={busy}
                aria-invalid={!tokenLimitValid}
                aria-describedby="resource-index-token-limit-note"
                onChange={(event) =>
                  setDefaultMaxOutputTokens(event.currentTarget.valueAsNumber)
                }
              />
              <small id="resource-index-token-limit-note">
                允许 256 至 1,048,576；未单独设置的管道节点继承此值。
              </small>
              {!tokenLimitValid ? (
                <strong role="alert">请输入允许范围内的整数。</strong>
              ) : null}
            </label>
          </section>
          <section>
            <h3>系统字段</h3>
            <div className="resource-manager__system-fields">
              {scheme.system_fields.map((field) => (
                <div key={field.field_id}>
                  <strong>{field.display_name}</strong>
                  <span>{field.field_id}</span>
                  <span>
                    {field.producer === "script"
                      ? "脚本"
                      : field.producer === "network_llm"
                        ? "联网 LLM"
                        : "LLM"}
                  </span>
                </div>
              ))}
            </div>
          </section>
          <section>
            <header>
              <h3>自定义字段</h3>
              <button
                type="button"
                title="添加自定义字段"
                disabled={busy || fields.length >= 32}
                onClick={addField}
                {...effectAttributes("press_feedback")}
              >
                <Plus size={16} aria-hidden="true" />
                添加字段
              </button>
            </header>
            <div className="resource-manager__custom-fields">
              {fields.length === 0 ? (
                <p>暂无自定义字段</p>
              ) : (
                fields.map((field, index) => (
                  <article key={field.field_id}>
                    <div className="resource-manager__field-grid">
                      <label>
                        <span>字段 ID</span>
                        <input
                          value={field.field_id}
                          maxLength={64}
                          onChange={(event) =>
                            updateField(index, (next) => {
                              next.field_id = event.currentTarget.value;
                            })
                          }
                        />
                      </label>
                      <label>
                        <span>显示名称</span>
                        <input
                          value={field.display_name}
                          maxLength={128}
                          onChange={(event) =>
                            updateField(index, (next) => {
                              next.display_name = event.currentTarget.value;
                            })
                          }
                        />
                      </label>
                      <label>
                        <span>格式</span>
                        <select
                          value={field.format}
                          onChange={(event) =>
                            updateField(index, (next) => {
                              const format = event.currentTarget
                                .value as ResourceIndexCustomFieldFormat;
                              Object.assign(
                                next,
                                applyResourceIndexCustomFieldFormat(
                                  next,
                                  format,
                                ),
                              );
                            })
                          }
                        >
                          {Object.entries(customFieldFormatLabels).map(
                            ([value, label]) => (
                              <option key={value} value={value}>
                                {label}
                              </option>
                            ),
                          )}
                        </select>
                      </label>
                      <label>
                        <span>最少数量</span>
                        <input
                          type="number"
                          min={1}
                          max={64}
                          disabled={
                            field.format === "paragraph" ||
                            field.format === "single_term" ||
                            field.format === "single_choice"
                          }
                          value={field.min_values}
                          onChange={(event) =>
                            updateField(index, (next) => {
                              next.min_values = Number(
                                event.currentTarget.value,
                              );
                            })
                          }
                        />
                      </label>
                      <label>
                        <span>最多数量</span>
                        <input
                          type="number"
                          min={1}
                          max={64}
                          disabled={
                            field.format === "paragraph" ||
                            field.format === "single_term" ||
                            field.format === "single_choice"
                          }
                          value={field.max_values}
                          onChange={(event) =>
                            updateField(index, (next) => {
                              next.max_values = Number(
                                event.currentTarget.value,
                              );
                            })
                          }
                        />
                      </label>
                    </div>
                    <label>
                      <span>字段解释</span>
                      <textarea
                        rows={2}
                        maxLength={2_048}
                        value={field.explanation ?? ""}
                        onChange={(event) =>
                          updateField(index, (next) => {
                            next.explanation = event.currentTarget.value;
                          })
                        }
                      />
                    </label>
                    <label>
                      <span>填写要求</span>
                      <textarea
                        rows={2}
                        maxLength={2_048}
                        value={field.instructions}
                        onChange={(event) =>
                          updateField(index, (next) => {
                            next.instructions = event.currentTarget.value;
                          })
                        }
                      />
                    </label>
                    {field.format === "single_choice" ||
                    field.format === "multi_choice" ? (
                      <label>
                        <span>固定选项（每行一个）</span>
                        <textarea
                          rows={3}
                          value={field.options.join("\n")}
                          onChange={(event) =>
                            updateField(index, (next) => {
                              next.options = event.currentTarget.value
                                .split(/\r?\n/u)
                                .map((value) => value.trim())
                                .filter((value) => value !== "");
                            })
                          }
                        />
                      </label>
                    ) : null}
                    <button
                      type="button"
                      className="resource-manager__remove-field"
                      title={`删除 ${field.display_name}`}
                      aria-label={`删除 ${field.display_name}`}
                      onClick={() =>
                        setFields((current) =>
                          current.filter(
                            (_, fieldIndex) => fieldIndex !== index,
                          ),
                        )
                      }
                      {...effectAttributes("press_feedback")}
                    >
                      <Trash2 size={16} aria-hidden="true" />
                    </button>
                  </article>
                ))
              )}
            </div>
            {validationErrors.length > 0 ? (
              <div
                className="resource-manager__scheme-errors"
                id="resource-index-scheme-errors"
                role="alert"
              >
                <strong>请先修正索引方案</strong>
                <ul>
                  {Array.from(new Set(validationErrors)).map((error) => (
                    <li key={error}>{error}</li>
                  ))}
                </ul>
              </div>
            ) : null}
          </section>
        </div>
        <footer>
          <span>{fields.length} 个自定义字段</span>
          <button
            type="button"
            disabled={busy || validationErrors.length > 0 || !tokenLimitValid}
            aria-describedby={
              validationErrors.length > 0
                ? "resource-index-scheme-errors"
                : undefined
            }
            onClick={() => onSave(fields, profileId, defaultMaxOutputTokens)}
            {...effectAttributes("press_feedback")}
          >
            <Save size={16} aria-hidden="true" />
            保存索引方案
          </button>
        </footer>
      </section>
    </div>
  );
}

export function ResourceCustomFields({
  values,
  definitions = [],
}: Readonly<{
  values: Readonly<Record<string, unknown>>;
  definitions?: readonly ResourceIndexCustomFieldDefinition[];
}>) {
  const entries = Object.entries(values);
  if (entries.length === 0) return null;
  const labels = new Map(
    definitions.map((field) => [field.field_id, field.display_name]),
  );

  return (
    <div className="resource-manager__custom-values">
      <h4>自定义字段</h4>
      <dl>
        {entries.map(([fieldId, value]) => (
          <div key={fieldId}>
            <dt>{labels.get(fieldId) ?? fieldId}</dt>
            <dd>{formatResourceCustomFieldValue(value)}</dd>
          </div>
        ))}
      </dl>
    </div>
  );
}

type ResourcePipelineFieldProjection = Readonly<{
  displayName: string;
  fieldId: string;
  producer: string | null;
  status: string;
  values: readonly unknown[];
  evidenceUrls: readonly string[];
  artifactIds: readonly string[];
}>;

export function ResourcePipelineFields({
  values,
  title = "管道索引字段",
}: Readonly<{
  values: Readonly<Record<string, unknown>>;
  title?: string;
}>) {
  const fields = Object.entries(values)
    .map(([fieldId, value]) => parseResourcePipelineField(fieldId, value))
    .filter(
      (field): field is ResourcePipelineFieldProjection => field !== null,
    );
  if (fields.length === 0) return null;

  return (
    <div className="resource-manager__pipeline-fields">
      <h4>{title}</h4>
      <dl>
        {fields.map((field) => (
          <div key={field.fieldId}>
            <dt title={field.fieldId}>
              <span>{field.displayName}</span>
              <small>
                {pipelineFieldStatusLabel(field.status)}
                {field.producer === null
                  ? ""
                  : ` · ${pipelineFieldProducerLabel(field.producer)}`}
              </small>
            </dt>
            <dd>
              {field.values.length === 0 ? (
                <span className="resource-manager__pipeline-field-empty">
                  {pipelineFieldEmptyDescription(field)}
                </span>
              ) : (
                <span>
                  {field.values
                    .map(formatResourcePipelineFieldValue)
                    .join("\n")}
                </span>
              )}
              {field.evidenceUrls.length === 0 ? null : (
                <span className="resource-manager__pipeline-field-evidence">
                  来源：
                  {field.evidenceUrls.map((url, index) => (
                    <a key={url} href={url} target="_blank" rel="noreferrer">
                      {index + 1}
                    </a>
                  ))}
                </span>
              )}
            </dd>
          </div>
        ))}
      </dl>
    </div>
  );
}

function parseResourcePipelineField(
  fieldId: string,
  value: unknown,
): ResourcePipelineFieldProjection {
  const record =
    typeof value === "object" && value !== null && !Array.isArray(value)
      ? (value as Readonly<Record<string, unknown>>)
      : null;
  if (record === null || !Array.isArray(record.values)) {
    return {
      displayName: fieldId,
      fieldId,
      producer: null,
      status: "legacy",
      values: Array.isArray(value) ? value : [value],
      evidenceUrls: [],
      artifactIds: [],
    };
  }
  const status = typeof record.status === "string" ? record.status : "unknown";
  const rawValues = record.values;
  const evidenceUrls = Array.isArray(record.evidence_urls)
    ? record.evidence_urls.filter(
        (candidate): candidate is string =>
          typeof candidate === "string" &&
          (candidate.startsWith("https://") || candidate.startsWith("http://")),
      )
    : [];
  const artifactIds = Array.isArray(record.artifact_ids)
    ? record.artifact_ids
        .filter(
          (candidate): candidate is string =>
            typeof candidate === "string" && candidate.trim() !== "",
        )
        .slice(0, 32)
    : [];
  return {
    displayName:
      typeof record.display_name === "string" &&
      record.display_name.trim() !== ""
        ? record.display_name
        : fieldId,
    fieldId,
    producer: typeof record.producer === "string" ? record.producer : null,
    status,
    values: rawValues,
    evidenceUrls,
    artifactIds,
  };
}

function pipelineFieldStatusLabel(status: string): string {
  const labels: Readonly<Record<string, string>> = {
    known: "已确认",
    unknown: "未知",
    conflict: "存在冲突",
    needs_confirmation: "待确认",
    legacy: "兼容值",
  };
  return labels[status] ?? status;
}

function pipelineFieldStatusDescription(status: string): string {
  if (status === "conflict") return "来源信息存在冲突，未写入确定值";
  if (status === "needs_confirmation") return "需要人工确认后再写入";
  if (status === "known") return "已确认，但该字段没有可显示的值";
  if (status === "legacy") return "旧格式字段没有可显示的值";
  return "现有事实或来源不足，保留为未知";
}

function pipelineFieldEmptyDescription(
  field: ResourcePipelineFieldProjection,
): string {
  if (field.status === "known" && field.artifactIds.length > 0) {
    return "正文已收纳至索引资料，可在下方资料区查看";
  }
  return pipelineFieldStatusDescription(field.status);
}

function pipelineFieldProducerLabel(producer: string): string {
  const labels: Readonly<Record<string, string>> = {
    script: "本地事实",
    llm: "模型语义",
    policy: "规则校验",
  };
  return labels[producer] ?? producer;
}

function formatResourcePipelineFieldValue(value: unknown): string {
  if (
    typeof value === "string" ||
    typeof value === "boolean" ||
    (typeof value === "number" && Number.isFinite(value)) ||
    value === null
  ) {
    return formatResourceCustomFieldValue(value);
  }
  try {
    return JSON.stringify(value, null, 2);
  } catch {
    return "无法显示（格式不受支持）";
  }
}

type CommonSemanticSlot =
  | "keywords"
  | "aliases"
  | "creators"
  | "series"
  | "languages"
  | "short_summary"
  | "long_summary"
  | "tags";

function pipelineFieldMatchesCommonSlot(
  fieldId: string,
  slot: CommonSemanticSlot,
): boolean {
  const suffixes: Readonly<Record<CommonSemanticSlot, readonly string[]>> = {
    keywords: [".key_concepts", ".search_keywords"],
    aliases: [".aliases"],
    creators: [".creators", ".creators_and_performers", ".embedded_credit"],
    series: [".series"],
    languages: [".language", ".languages"],
    short_summary: [".concise_summary", ".local_summary", ".release_summary"],
    long_summary: [
      ".research_overview",
      ".research_context",
      ".listening_context",
      ".research_assessment",
    ],
    tags: [".tags"],
  };
  return suffixes[slot].some((suffix) => fieldId.endsWith(suffix));
}

export function semanticDepthPlaceholder(
  slot: CommonSemanticSlot,
  pipelineFieldCollections: readonly Readonly<Record<string, unknown>>[],
): string {
  const matching = pipelineFieldCollections.flatMap((fields) =>
    Object.entries(fields)
      .filter(([fieldId]) => pipelineFieldMatchesCommonSlot(fieldId, slot))
      .map(([, value]) => parseResourcePipelineField("", value)),
  );
  if (matching.length === 0) return "当前索引深度未执行";
  const statuses = matching.map((field) => field.status);
  if (statuses.includes("needs_confirmation")) return "字段等待人工确认";
  if (statuses.includes("conflict")) return "来源信息存在冲突";
  if (
    matching.some(
      (field) => field?.status === "known" && field.artifactIds.length > 0,
    )
  ) {
    return "正文已收纳至索引资料，可在下方资料区查看";
  }
  if (statuses.includes("unknown")) return "现有事实或来源不足";
  return "已执行，暂无可显示值";
}

function factStatusLabel(status: string): string {
  switch (status) {
    case "known":
      return "已确认";
    case "not_available":
      return "暂无";
    case "unknown":
      return "无法确定";
    case "conflict":
      return "存在冲突";
    case "needs_confirmation":
      return "待人工确认";
    default:
      return "待人工确认";
  }
}

function factProvenanceLabel(provenance: ResourceIndexFactProvenance): string {
  const layer =
    provenance.kind === "script"
      ? "脚本"
      : provenance.kind === "model_generated"
        ? "模型生成"
        : provenance.kind === "human_override"
          ? "人工修正"
          : "旧索引迁移";
  return provenance.producer_id.trim() === ""
    ? layer
    : `${layer} · ${provenance.producer_id}`;
}

function factValueDisplay(value: ResourceIndexFieldValue): string {
  if (value.status !== "known") {
    return value.field_id === "fact.series"
      ? "暂无"
      : factStatusLabel(value.status);
  }
  if (value.values.length === 0) return "暂无";
  if (value.values.length === 1 && typeof value.values[0] === "string") {
    return value.values[0] as string;
  }
  return JSON.stringify(value.values, null, 2);
}

function factDraftEditorValue(
  draft: string,
  cardinality: ResourceFactFieldCardinality,
): string {
  if (cardinality !== "multiple") return draft;
  const trimmed = draft.trim();
  if (trimmed === "") return "";
  try {
    const parsed = JSON.parse(trimmed) as unknown;
    if (Array.isArray(parsed)) {
      return parsed
        .map((value) =>
          typeof value === "string" ? value : JSON.stringify(value),
        )
        .join("\n");
    }
  } catch {
    // New drafts are already stored as one visible value per line.
  }
  return draft;
}

export function factDraftValue(
  value: ResourceIndexFieldValue,
  cardinality: ResourceFactFieldCardinality = resourceFactFieldCardinality({
    field_id: value.field_id,
  }),
): string {
  if (value.status !== "known") return "";
  if (cardinality !== "multiple") return factValueDisplay(value);
  return value.values
    .map((entry) => (typeof entry === "string" ? entry : JSON.stringify(entry)))
    .join("\n");
}

export function factReplacementFromDraft(
  fieldId: string,
  draft: string,
  cardinality: ResourceFactFieldCardinality = resourceFactFieldCardinality({
    field_id: fieldId,
  }),
): ResourceIndexFieldValue {
  const trimmed = draft.trim();
  if (trimmed === "") {
    throw new Error("resource.index_fact_blank_value");
  }
  let values: unknown[];
  if (cardinality === "multiple") {
    let parsed: unknown;
    try {
      parsed = JSON.parse(trimmed) as unknown;
    } catch {
      parsed = undefined;
    }
    values = Array.isArray(parsed)
      ? parsed
      : trimmed
          .split(/\r?\n/u)
          .map((value) => value.trim())
          .filter((value) => value !== "");
  } else {
    let parsed: unknown = trimmed;
    try {
      parsed = JSON.parse(trimmed) as unknown;
    } catch {
      // Plain human text is the common scalar case; structured JSON remains
      // available for fields whose frozen contract accepts it.
    }
    values = Array.isArray(parsed) ? parsed : [parsed];
  }
  return {
    field_id: fieldId,
    status: "known",
    values,
    evidence_urls: [],
  };
}

function factNotAvailableReplacement(fieldId: string): ResourceIndexFieldValue {
  return {
    field_id: fieldId,
    status: "not_available",
    values: [],
    evidence_urls: [],
  } as unknown as ResourceIndexFieldValue;
}

function ResourceStageFactRow({
  itemLabel,
  displayName,
  value,
  provenance,
  editable,
  cardinality = "single",
  notAvailableAllowed,
  showNoExternalReference = false,
  deferredDraft,
  hasHumanOverride,
  busy,
  onSave,
  onMarkUnavailable,
  onReset,
}: Readonly<{
  itemLabel: string;
  displayName: string;
  value: ResourceIndexFieldValue;
  provenance: ResourceIndexFactProvenance;
  editable: boolean;
  cardinality?: ResourceFactFieldCardinality;
  notAvailableAllowed?: boolean;
  showNoExternalReference?: boolean;
  deferredDraft?:
    | Readonly<{
        draft: ResourceReviewFieldDraft | undefined;
        onChange: (draft: ResourceReviewFieldDraft) => void;
        onReset: () => void;
      }>
    | undefined;
  hasHumanOverride: boolean;
  busy: boolean;
  onSave: (draft: string) => Promise<void>;
  onMarkUnavailable: () => Promise<void>;
  onReset: () => Promise<void>;
}>) {
  const [draft, setDraft] = useState(() => factDraftValue(value, cardinality));
  const [saving, setSaving] = useState<"save" | "unavailable" | "reset" | null>(
    null,
  );
  const [rowError, setRowError] = useState<string | null>(null);
  const evidenceUrls = uniqueStrings(
    value.evidence_urls,
    provenance.source_urls,
  );
  const allowsNotAvailable =
    notAvailableAllowed ?? resourceFactFieldAllowsNotAvailable(value.field_id);

  async function commit(kind: "save" | "unavailable" | "reset") {
    setSaving(kind);
    setRowError(null);
    try {
      if (kind === "save") await onSave(draft);
      else if (kind === "unavailable") await onMarkUnavailable();
      else await onReset();
    } catch (saveError) {
      setRowError(
        saveError instanceof Error
          ? saveError.message === "resource.index_fact_patch_revision_conflict"
            ? "内容已变化，已刷新；请重新填写后保存"
            : saveError.message === "resource.index_fact_blank_value"
              ? "请填写明确值，或显式选择“暂无”"
              : "保存失败，未写入这项修正"
          : "保存失败，未写入这项修正",
      );
    } finally {
      setSaving(null);
    }
  }

  return (
    <div className="resource-manager__stage-fact-row">
      <div className="resource-manager__stage-fact-heading">
        <strong>{displayName}</strong>
        <span>{itemLabel}</span>
      </div>
      <div className="resource-manager__stage-fact-meta">
        <span
          className={
            factStatusPassesReview(value.status, value.field_id)
              ? undefined
              : "resource-manager__fact-status--unresolved"
          }
        >
          {factStatusLabel(value.status)}
        </span>
        <span>{factProvenanceLabel(provenance)}</span>
      </div>
      {editable ? (
        <>
          <textarea
            rows={cardinality === "multiple" ? 4 : 2}
            value={
              deferredDraft?.draft?.status === "not_available"
                ? ""
                : factDraftEditorValue(
                    deferredDraft?.draft?.value ?? draft,
                    cardinality,
                  )
            }
            disabled={
              busy ||
              saving !== null ||
              deferredDraft?.draft?.status === "not_available"
            }
            aria-label={`编辑 ${displayName}`}
            placeholder={
              cardinality === "multiple"
                ? "每行填写一个值；空白不会自动变成“暂无”"
                : value.field_id === "fact.series"
                  ? "暂无系列时请选择“暂无”"
                  : "填写明确值；空白不会自动变成“暂无”"
            }
            onChange={(event) => {
              const value = event.currentTarget.value;
              if (deferredDraft === undefined) setDraft(value);
              else deferredDraft.onChange({ status: "known", value });
            }}
          />
          <div className="resource-manager__stage-fact-actions">
            {deferredDraft === undefined ? (
              <>
                <button
                  type="button"
                  disabled={busy || saving !== null || draft.trim() === ""}
                  onClick={() => void commit("save")}
                  {...effectAttributes("press_feedback")}
                >
                  {saving === "save" ? (
                    <LoaderCircle
                      className="resource-manager__spinner"
                      size={14}
                      aria-hidden="true"
                    />
                  ) : (
                    <Save size={14} aria-hidden="true" />
                  )}
                  保存修正
                </button>
                {allowsNotAvailable ? (
                  <button
                    type="button"
                    disabled={busy || saving !== null}
                    title="明确记录此字段没有适用值"
                    onClick={() => void commit("unavailable")}
                    {...effectAttributes("press_feedback")}
                  >
                    暂无
                  </button>
                ) : null}
                <button
                  type="button"
                  disabled={busy || saving !== null || !hasHumanOverride}
                  title="移除人工修正，恢复模型生成值"
                  onClick={() => void commit("reset")}
                  {...effectAttributes("press_feedback")}
                >
                  <ListRestart size={14} aria-hidden="true" />
                  恢复生成值
                </button>
              </>
            ) : (
              <>
                <label className="resource-manager__stage-fact-status-control">
                  <span>本轮处理</span>
                  <select
                    aria-label={`设置 ${displayName} 的审查状态`}
                    value={
                      deferredDraft.draft?.status ??
                      (factStatusPassesReview(value.status, value.field_id)
                        ? "current"
                        : "")
                    }
                    disabled={busy}
                    onChange={(event) => {
                      const status = event.currentTarget.value;
                      if (status === "" || status === "current") {
                        deferredDraft.onReset();
                      } else if (status === "not_available") {
                        deferredDraft.onChange({
                          status: "not_available",
                          value: "",
                        });
                      } else {
                        deferredDraft.onChange({
                          status: "known",
                          value: factDraftEditorValue(
                            deferredDraft.draft?.value ??
                              factDraftValue(value, cardinality),
                            cardinality,
                          ),
                        });
                      }
                    }}
                  >
                    {factStatusPassesReview(value.status, value.field_id) ? (
                      <option value="current">沿用当前结果</option>
                    ) : (
                      <option value="">请选择处理方式</option>
                    )}
                    <option value="known">填写值</option>
                    {allowsNotAvailable ? (
                      <option value="not_available">暂无</option>
                    ) : null}
                  </select>
                </label>
                <button
                  type="button"
                  disabled={busy || deferredDraft.draft === undefined}
                  title="移除本轮审查草稿，恢复进入审查时的值"
                  onClick={deferredDraft.onReset}
                  {...effectAttributes("press_feedback")}
                >
                  <ListRestart size={14} aria-hidden="true" />
                  恢复本轮初始值
                </button>
              </>
            )}
          </div>
        </>
      ) : (
        <p className="resource-manager__stage-fact-value">
          {factValueDisplay(value)}
        </p>
      )}
      {evidenceUrls.length === 0 ? (
        showNoExternalReference ? (
          <div className="resource-manager__stage-fact-sources">
            <span>
              {provenance.kind === "model_generated"
                ? "LLM 自身填写（无外部引用）"
                : "无外部引用"}
            </span>
          </div>
        ) : null
      ) : (
        <div className="resource-manager__stage-fact-sources">
          {evidenceUrls.map((url) => (
            <a key={url} href={url} target="_blank" rel="noreferrer">
              {url}
            </a>
          ))}
        </div>
      )}
      {rowError === null ? null : <p role="alert">{rowError}</p>}
    </div>
  );
}

export function ResourceStageFacts({
  resource,
  itemId = null,
  factFieldDefinitions,
  busy,
  onPatch,
  reviewMode = false,
  reviewFieldDrafts = {},
  onReviewFieldChange,
  onReviewFieldReset,
}: Readonly<{
  resource: ResourceManagerResourceInfo;
  itemId?: string | null;
  factFieldDefinitions: readonly ResourceFactFieldDefinition[];
  busy: boolean;
  onPatch: (
    fieldOverrides: ResourceIndexFactOverridePatch[],
    classificationOverrides: ResourceIndexClassificationOverridePatch[],
  ) => Promise<ResourceIndexFactPatchResult>;
  reviewMode?: boolean;
  reviewFieldDrafts?:
    | Readonly<Record<string, ResourceReviewFieldDraft>>
    | undefined;
  onReviewFieldChange?:
    | ((
        itemId: string | null,
        fieldId: string,
        fieldDraft: ResourceReviewFieldDraft,
      ) => void)
    | undefined;
  onReviewFieldReset?:
    | ((itemId: string | null, fieldId: string) => void)
    | undefined;
}>) {
  const snapshot: ResourceIndexFactSnapshot | null =
    resource.index_stage.fact_snapshot;
  if (snapshot === null) {
    return (
      <section className="resource-manager__stage-facts resource-manager__detail-section--empty">
        <h3>第一阶段事实索引</h3>
        <p className="resource-manager__detail-empty">
          尚未形成事实索引快照。完成事实索引后，可在这里核对并人工修正模型字段。
        </p>
      </section>
    );
  }
  const fieldNames = new Map(
    factFieldDefinitions.map((definition) => [
      definition.field_id,
      definition.display_name,
    ]),
  );
  const notAvailableRules = new Map(
    factFieldDefinitions.map((definition) => [
      definition.field_id,
      definition.not_available_allowed ??
        resourceFactFieldAllowsNotAvailable(definition.field_id),
    ]),
  );
  const cardinalities = new Map(
    factFieldDefinitions.map((definition) => [
      definition.field_id,
      resourceFactFieldCardinality(definition),
    ]),
  );
  const itemNames = new Map(
    resource.items.map((item) => [
      item.item_id,
      item.llm_semantics.name ?? item.item_id,
    ]),
  );
  const humanOverrides = new Map(
    snapshot.human_overrides.map((fact) => [
      factKey(fact.item_id, fact.value.field_id),
      fact,
    ]),
  );
  const showsAllFacts =
    !reviewMode && (itemId === null || itemId === undefined);
  const scriptValues = snapshot.script_values.filter(
    (fact) =>
      resourceIndexReviewFieldIsVisible(fact.value.field_id) &&
      (showsAllFacts || fact.item_id === itemId),
  );
  const generatedValues = snapshot.generated_values.filter(
    (fact) =>
      resourceIndexReviewFieldIsVisible(fact.value.field_id) &&
      (showsAllFacts || fact.item_id === itemId),
  );
  const visibleFactKeys = new Set(
    [...scriptValues, ...generatedValues].map((fact) =>
      factKey(fact.item_id, fact.value.field_id),
    ),
  );
  const missingRequiredFacts = reviewMode
    ? snapshot.required_facts.filter(
        (required) =>
          (showsAllFacts || required.item_id === itemId) &&
          resourceIndexReviewFieldIsVisible(required.field_id) &&
          !visibleFactKeys.has(factKey(required.item_id, required.field_id)),
      )
    : [];

  function itemLabel(itemId: string | null): string {
    return itemId === null
      ? "资源包"
      : (itemNames.get(itemId) ?? `资源项 ${itemId}`);
  }

  return (
    <section className="resource-manager__stage-facts">
      <div className="resource-manager__stage-facts-header">
        <h3>第一阶段事实索引</h3>
        <span>
          快照 {snapshot.revision} · 代次 {snapshot.generation} ·
          {reviewMode
            ? " 待人工审核"
            : resource.index_stage.receipts.facts?.status === "completed"
              ? " 已完成"
              : " 待补全"}
        </span>
      </div>
      <p className="resource-manager__stage-facts-note">
        脚本事实只读；模型生成字段可保存人工修正。空白不能代替“暂无”，必须显式选择字段状态。
      </p>
      <div className="resource-manager__stage-fact-list">
        {scriptValues.map((fact) => (
          <ResourceStageFactRow
            key={`script-${factKey(fact.item_id, fact.value.field_id)}`}
            itemLabel={itemLabel(fact.item_id)}
            displayName={
              fieldNames.get(fact.value.field_id) ?? fact.value.field_id
            }
            value={fact.value}
            provenance={fact.provenance}
            editable={false}
            cardinality={
              cardinalities.get(fact.value.field_id) ??
              resourceFactFieldCardinality({ field_id: fact.value.field_id })
            }
            hasHumanOverride={false}
            busy={busy}
            onSave={async () => undefined}
            onMarkUnavailable={async () => undefined}
            onReset={async () => undefined}
          />
        ))}
        {generatedValues.map((generated) => {
          const key = factKey(generated.item_id, generated.value.field_id);
          const human = humanOverrides.get(key);
          const effective = human ?? generated;
          return (
            <ResourceStageFactRow
              key={`generated-${key}`}
              itemLabel={itemLabel(generated.item_id)}
              displayName={
                fieldNames.get(generated.value.field_id) ??
                generated.value.field_id
              }
              value={effective.value}
              provenance={effective.provenance}
              editable={true}
              cardinality={
                cardinalities.get(generated.value.field_id) ??
                resourceFactFieldCardinality({
                  field_id: generated.value.field_id,
                })
              }
              notAvailableAllowed={
                notAvailableRules.get(generated.value.field_id) ??
                resourceFactFieldAllowsNotAvailable(generated.value.field_id)
              }
              showNoExternalReference={reviewMode}
              deferredDraft={
                reviewMode
                  ? {
                      draft: reviewFieldDrafts[generated.value.field_id],
                      onChange: (fieldDraft) =>
                        onReviewFieldChange?.(
                          generated.item_id,
                          generated.value.field_id,
                          fieldDraft,
                        ),
                      onReset: () =>
                        onReviewFieldReset?.(
                          generated.item_id,
                          generated.value.field_id,
                        ),
                    }
                  : undefined
              }
              hasHumanOverride={human !== undefined}
              busy={busy}
              onSave={async (draft) => {
                const replacement = factReplacementFromDraft(
                  generated.value.field_id,
                  draft,
                  cardinalities.get(generated.value.field_id) ??
                    resourceFactFieldCardinality({
                      field_id: generated.value.field_id,
                    }),
                );
                const provenance = humanFactProvenance();
                await onPatch(
                  [
                    {
                      item_id: generated.item_id,
                      field_id: generated.value.field_id,
                      replacement,
                      provenance,
                    },
                  ],
                  [],
                );
              }}
              onMarkUnavailable={async () => {
                const replacement = factNotAvailableReplacement(
                  generated.value.field_id,
                );
                await onPatch(
                  [
                    {
                      item_id: generated.item_id,
                      field_id: generated.value.field_id,
                      replacement,
                      provenance: humanFactProvenance(),
                    },
                  ],
                  [],
                );
              }}
              onReset={async () => {
                await onPatch(
                  [
                    {
                      item_id: generated.item_id,
                      field_id: generated.value.field_id,
                      replacement: null,
                      provenance: humanFactProvenance(),
                    },
                  ],
                  [],
                );
              }}
            />
          );
        })}
        {missingRequiredFacts.map((required) => (
          <ResourceStageFactRow
            key={`missing-${factKey(required.item_id, required.field_id)}`}
            itemLabel={itemLabel(required.item_id)}
            displayName={fieldNames.get(required.field_id) ?? required.field_id}
            value={{
              field_id: required.field_id,
              status: "unknown",
              values: [],
              evidence_urls: [],
            }}
            provenance={humanFactProvenance()}
            editable={true}
            cardinality={
              cardinalities.get(required.field_id) ??
              resourceFactFieldCardinality({ field_id: required.field_id })
            }
            notAvailableAllowed={
              notAvailableRules.get(required.field_id) ??
              resourceFactFieldAllowsNotAvailable(required.field_id)
            }
            deferredDraft={{
              draft: reviewFieldDrafts[required.field_id],
              onChange: (fieldDraft) =>
                onReviewFieldChange?.(
                  required.item_id,
                  required.field_id,
                  fieldDraft,
                ),
              onReset: () =>
                onReviewFieldReset?.(required.item_id, required.field_id),
            }}
            hasHumanOverride={false}
            busy={busy}
            onSave={async () => undefined}
            onMarkUnavailable={async () => undefined}
            onReset={async () => undefined}
          />
        ))}
      </div>
    </section>
  );
}

export function ResourceClassificationEvidence({
  classification,
}: Readonly<{
  classification: ResourceIndexClassificationValueView | null;
}>) {
  const sourceUrls = uniqueStrings(
    classification?.provenance.source_urls ?? [],
  );
  const confidence = classification?.confidence_basis_points;
  return (
    <dl className="resource-manager__review-classification-evidence">
      <dt>分类依据</dt>
      <dd>{classification?.rationale?.trim() || "未提供分类理由"}</dd>
      <dt>模型置信度</dt>
      <dd>
        {confidence === null || confidence === undefined
          ? "未提供"
          : `${(confidence / 100).toFixed(confidence % 100 === 0 ? 0 : 2)}%`}
      </dd>
      <dt>外部引用</dt>
      <dd>
        {sourceUrls.length === 0
          ? classification?.provenance.kind === "model_generated"
            ? "LLM 自身填写（无外部引用）"
            : "无外部引用"
          : sourceUrls.map((url) => (
              <a key={url} href={url} target="_blank" rel="noreferrer">
                {url}
              </a>
            ))}
      </dd>
    </dl>
  );
}

type ResourceReviewSearchDiagnostic =
  ResourceIndexReviewSearchDiagnostics["searches"][number];
type ResourceReviewSearchResult =
  ResourceReviewSearchDiagnostic["result_summaries"][number];

function resourceReviewSearchKindLabel(
  search: ResourceReviewSearchDiagnostic,
): string {
  const kind = search.kind === "broad" ? "首轮综合检索" : "字段定向补充检索";
  const origin = {
    model_planned: "模型规划查询",
    deterministic_fallback: "规则兜底查询",
    targeted_followup: "未完成字段补查",
    legacy_unknown: "历史来源未记录",
  }[search.query_origin];
  return `${kind} · ${origin}`;
}

function resourceReviewSearchProviderLabel(
  provider: ResourceReviewSearchDiagnostic["provider"],
): string {
  if (provider === null || provider === undefined) return "未获得渠道结果";
  return {
    so360_html: "360 搜索",
    deepseek_api: "DeepSeek 搜索",
  }[provider];
}

function resourceReviewSearchOutcomeLabel(
  outcome: ResourceReviewSearchDiagnostic["outcome"],
): string {
  return {
    evidence_found: "找到可用证据",
    no_results: "未返回搜索结果",
    all_results_rejected: "搜索结果全部未采用",
    search_failed: "搜索失败",
  }[outcome];
}

function resourceReviewSearchResultLabel(
  result: ResourceReviewSearchResult,
): string {
  return result.disposition === "evidence_accepted" ? "已采用" : "未采用";
}

export function ResourceReviewSearchDiagnostics({
  diagnostics,
  targetItemId,
  fieldDefinitions,
}: Readonly<{
  diagnostics: ResourceIndexReviewSearchDiagnostics | null | undefined;
  targetItemId: string | null;
  fieldDefinitions: readonly ResourceFactFieldDefinition[];
}>) {
  const fieldNames = new Map(
    fieldDefinitions.map((field) => [field.field_id, field.display_name]),
  );
  if (diagnostics === null || diagnostics === undefined) {
    return (
      <section className="resource-manager__search-diagnostics">
        <h3>检索诊断</h3>
        <p className="resource-manager__search-diagnostics-empty">
          历史任务未保留检索诊断
        </p>
      </section>
    );
  }
  if (diagnostics.total_search_count === 0) {
    return (
      <section className="resource-manager__search-diagnostics">
        <h3>检索诊断</h3>
        <p className="resource-manager__search-diagnostics-empty">
          本次索引没有执行网络搜索
        </p>
      </section>
    );
  }

  const searches = diagnostics.searches.filter(
    (search) => (search.target_item_id ?? null) === targetItemId,
  );
  return (
    <section className="resource-manager__search-diagnostics">
      <div className="resource-manager__search-diagnostics-heading">
        <h3>检索诊断</h3>
        <span>
          本审核单元共 {diagnostics.total_search_count} 次
          {diagnostics.omitted_search_count > 0
            ? ` · ${diagnostics.omitted_search_count} 次因容量限制未展示`
            : ""}
        </span>
      </div>
      {searches.length === 0 ? (
        <p className="resource-manager__search-diagnostics-empty">
          当前范围没有保留可展示的检索记录
        </p>
      ) : (
        <div className="resource-manager__search-diagnostics-list">
          {searches.map((search) => (
            <article
              key={`${search.sequence}:${search.query}`}
              className="resource-manager__search-diagnostic"
              data-search-outcome={search.outcome}
            >
              <header>
                <strong>
                  第 {search.sequence} 次 ·{" "}
                  {search.kind === "broad" ? "综合检索" : "定向补查"}
                </strong>
                <span
                  className={`resource-manager__search-outcome resource-manager__search-outcome--${search.outcome}`}
                >
                  {resourceReviewSearchOutcomeLabel(search.outcome)}
                </span>
              </header>
              <dl>
                <dt>查询</dt>
                <dd>
                  <code>{search.query}</code>
                </dd>
                <dt>用途</dt>
                <dd>{resourceReviewSearchKindLabel(search)}</dd>
                <dt>覆盖字段</dt>
                <dd>
                  {search.covered_field_ids
                    .map((fieldId) => fieldNames.get(fieldId) ?? fieldId)
                    .join("、")}
                </dd>
                <dt>渠道</dt>
                <dd>{resourceReviewSearchProviderLabel(search.provider)}</dd>
                <dt>执行</dt>
                <dd>
                  {search.attempt_count} 次尝试 ·{" "}
                  {formatTime(search.completed_at_unix_ms)}
                  {search.provider_truncated ? " · 渠道结果已截断" : ""}
                </dd>
                <dt>结果</dt>
                <dd>
                  {search.raw_result_count} 条返回 ·{" "}
                  {search.evidence_accepted_result_count} 条采用 ·{" "}
                  {search.rejected_result_count} 条未采用
                  {search.relevance_mode === "legacy_unchecked"
                    ? " · 旧流程未单独判定相关性"
                    : ""}
                </dd>
                {search.last_error_code === null ||
                search.last_error_code === undefined ? null : (
                  <>
                    <dt>错误记录</dt>
                    <dd>
                      <code>{search.last_error_code}</code>
                    </dd>
                  </>
                )}
              </dl>
              {search.result_summaries.length === 0 ? (
                <p className="resource-manager__search-results-empty">
                  {search.raw_result_count === 0
                    ? "没有可展示的搜索结果"
                    : "搜索结果摘要未保留"}
                </p>
              ) : (
                <div className="resource-manager__search-results">
                  {search.result_summaries.map((result) => (
                    <div
                      key={`${result.rank}:${result.url}`}
                      className={`resource-manager__search-result resource-manager__search-result--${result.disposition}`}
                    >
                      <div className="resource-manager__search-result-heading">
                        <span>{resourceReviewSearchResultLabel(result)}</span>
                        <a href={result.url} target="_blank" rel="noreferrer">
                          <ExternalLink size={13} aria-hidden="true" />
                          {result.title}
                        </a>
                      </div>
                      <code className="resource-manager__search-result-url">
                        {result.url}
                      </code>
                      <p>
                        {result.snippet?.trim() || "搜索渠道未返回结果短摘要"}
                      </p>
                      {result.reason_code === null ||
                      result.reason_code === undefined ? null : (
                        <small>
                          未采用原因：<code>{result.reason_code}</code>
                        </small>
                      )}
                    </div>
                  ))}
                </div>
              )}
              {search.omitted_result_summary_count > 0 ? (
                <p className="resource-manager__search-results-omitted">
                  另有 {search.omitted_result_summary_count}{" "}
                  条结果未在详情中展开
                </p>
              ) : null}
            </article>
          ))}
        </div>
      )}
    </section>
  );
}

function unifiedIndexCompatibilityLabel(
  compatibility: ResourceIndexView["sections"][number]["compatibility"],
): string {
  switch (compatibility) {
    case "current":
      return "当前结构";
    case "corrupt":
      return "内容损坏";
    case "definition_changed":
      return "字段定义已更新，只读显示";
    case "classification_changed":
      return "分类定义已更新，只读显示";
    case "removed_legacy":
      return "旧字段已移除，只读显示";
    case "legacy_readable":
    case "legacy_read_only":
    case "unmapped_legacy":
      return "旧版结构，只读显示";
  }
}

function unifiedIndexFieldLabel(
  field: ResourceIndexView["sections"][number]["fields"][number],
): string {
  const definition = field.current_definition ?? field.frozen_definition;
  if (typeof definition === "object" && definition !== null) {
    const displayName = (definition as Record<string, unknown>).display_name;
    if (typeof displayName === "string" && displayName.trim() !== "") {
      return displayName;
    }
  }
  return field.stable_field_key.split(":").at(-1) ?? field.stable_field_key;
}

function unifiedIndexValues(values: readonly unknown[]): string {
  if (values.length === 0) return "暂无";
  return values
    .map((value) => {
      if (typeof value === "string") return value;
      try {
        return JSON.stringify(value);
      } catch {
        return String(value);
      }
    })
    .join("、");
}

type ResourceUnifiedIndexItem = Readonly<{
  itemId: string;
  displayName: string;
  classificationId: string | null;
  relation: "standalone" | "primary" | "attachment";
  compatibility: ResourceIndexView["sections"][number]["compatibility"];
  sectionCount: number;
  sourceCount: number;
  sourceRefs: readonly string[];
}>;

type ResourceUnifiedIndexTarget = Readonly<{
  targetKind: "package" | "item";
  relation: "standalone" | "primary" | "attachment";
}>;

function unifiedIndexExtensionObject(
  section: ResourceIndexView["sections"][number],
  extensionKey: string,
): Readonly<Record<string, unknown>> | null {
  const value = section.extensions.find(
    (extension) => extension.extension_key === extensionKey,
  )?.value;
  return typeof value === "object" && value !== null
    ? (value as Readonly<Record<string, unknown>>)
    : null;
}

function unifiedIndexIdentityName(
  section: ResourceIndexView["sections"][number],
): string | null {
  const envelope = unifiedIndexExtensionObject(section, "identity");
  const identity = envelope?.value;
  if (typeof identity !== "object" || identity === null) return null;
  const canonicalName = (identity as Readonly<Record<string, unknown>>)
    .canonical_name;
  return typeof canonicalName === "string" && canonicalName.trim() !== ""
    ? canonicalName.trim()
    : null;
}

function unifiedIndexClassificationId(
  section: ResourceIndexView["sections"][number],
): string | null {
  const classification = unifiedIndexExtensionObject(
    section,
    "classification",
  )?.classification_id;
  return typeof classification === "string" && classification !== ""
    ? classification
    : null;
}

function unifiedIndexBoundaryTarget(
  section: ResourceIndexView["sections"][number],
): ResourceUnifiedIndexTarget | null {
  const boundary = unifiedIndexExtensionObject(section, "boundary");
  const targetKind = boundary?.target_kind;
  const relation = boundary?.relation;
  if (targetKind !== "package" && targetKind !== "item") return null;
  if (
    relation !== "standalone" &&
    relation !== "primary" &&
    relation !== "attachment"
  ) {
    return null;
  }
  return { targetKind, relation };
}

function unifiedIndexSourceLocators(
  section: ResourceIndexView["sections"][number],
) {
  return section.source_locators ?? [];
}

export function resourceUnifiedIndexItems(
  view: ResourceIndexView | null,
): readonly ResourceUnifiedIndexItem[] {
  const items = new Map<string, ResourceUnifiedIndexItem>();
  for (const section of view?.sections ?? []) {
    const target = unifiedIndexBoundaryTarget(section);
    const sourceLocators = unifiedIndexSourceLocators(section);
    if (
      section.stage_id === "stage1_legacy" ||
      section.item_id === null ||
      target?.targetKind !== "item"
    ) {
      continue;
    }
    const current = items.get(section.item_id);
    items.set(section.item_id, {
      itemId: section.item_id,
      displayName:
        current?.displayName ??
        unifiedIndexIdentityName(section) ??
        section.item_id,
      classificationId:
        current?.classificationId ?? unifiedIndexClassificationId(section),
      relation: current?.relation ?? target.relation,
      compatibility: current?.compatibility ?? section.compatibility,
      sectionCount: (current?.sectionCount ?? 0) + 1,
      sourceCount: (current?.sourceCount ?? 0) + sourceLocators.length,
      sourceRefs: [
        ...new Set([
          ...(current?.sourceRefs ?? []),
          ...sourceLocators.map((locator) => locator.relative_ref),
        ]),
      ],
    });
  }
  return [...items.values()].sort((left, right) =>
    left.itemId.localeCompare(right.itemId),
  );
}

function unifiedIndexRelationLabel(
  relation: ResourceUnifiedIndexItem["relation"],
): string {
  switch (relation) {
    case "standalone":
      return "独立资源项";
    case "primary":
      return "主体资源项";
    case "attachment":
      return "附属资源项";
  }
}

function unifiedIndexSourceKindLabel(
  kind: "file" | "directory" | "virtual",
): string {
  switch (kind) {
    case "file":
      return "文件";
    case "directory":
      return "文件夹";
    case "virtual":
      return "虚拟来源";
  }
}

function ResourceUnifiedIndexSectionFacts({
  section,
}: Readonly<{ section: ResourceIndexView["sections"][number] }>) {
  const sourceLocators = unifiedIndexSourceLocators(section);
  const currentFields = section.fields.filter(
    (field) => field.compatibility === "current",
  );
  const historicalFields = section.fields.filter(
    (field) => field.compatibility !== "current",
  );
  return (
    <article key={`${section.record_id}-${section.publication_revision}`}>
      <header>
        <strong>{section.stage_id}</strong>
        <span>{unifiedIndexCompatibilityLabel(section.compatibility)}</span>
      </header>
      {section.compatibility === "corrupt" ? (
        <p className="resource-manager__artifact-error">
          这一段正式索引未通过完整性校验，其他索引段仍可正常读取。
        </p>
      ) : currentFields.length === 0 ? (
        <p className="resource-manager__detail-empty">
          当前结构未提供可直接展示的字段。
        </p>
      ) : (
        <dl className="resource-manager__detail-grid">
          {currentFields.map((field) => (
            <Fragment key={field.stable_field_key}>
              <dt>{unifiedIndexFieldLabel(field)}</dt>
              <dd>{unifiedIndexValues(field.values)}</dd>
            </Fragment>
          ))}
        </dl>
      )}
      {historicalFields.length === 0 ? null : (
        <details className="resource-manager__legacy-fields">
          <summary>历史字段（{historicalFields.length}）</summary>
          <p>这些内容不会参与当前索引判断，可手动复制到现行字段。</p>
          <dl className="resource-manager__detail-grid">
            {historicalFields.map((field) => (
              <Fragment key={field.stable_field_key}>
                <dt>
                  {unifiedIndexFieldLabel(field)}
                  <code>{field.stable_field_key}</code>
                </dt>
                <dd>{unifiedIndexValues(field.values)}</dd>
              </Fragment>
            ))}
          </dl>
        </details>
      )}
      {sourceLocators.length === 0 ? null : (
        <div className="resource-manager__unified-index-sources">
          <strong>资源源位置</strong>
          <ul>
            {sourceLocators.map((locator) => (
              <li key={locator.relative_ref}>
                <span>{locator.relative_ref}</span>
                <small>{unifiedIndexSourceKindLabel(locator.kind)}</small>
              </li>
            ))}
          </ul>
        </div>
      )}
    </article>
  );
}

export function ResourceUnifiedIndexFacts({
  view,
  loading,
  error,
  selectedItemId,
  onSelectItem,
  onBack,
}: Readonly<{
  view: ResourceIndexView | null;
  loading: boolean;
  error: string | null;
  selectedItemId?: string | null;
  onSelectItem?: (itemId: string) => void;
  onBack?: () => void;
}>) {
  const sections =
    view?.sections.filter((section) => section.stage_id !== "stage1_legacy") ??
    [];
  const activeItemId =
    selectedItemId === undefined ? (view?.item_id ?? null) : selectedItemId;
  const items = resourceUnifiedIndexItems(view);
  const showItemDirectory = activeItemId === null && items.length > 0;
  const visibleSections =
    activeItemId === null
      ? sections.filter((section) => {
          const target = unifiedIndexBoundaryTarget(section);
          return (
            target?.targetKind === "package" ||
            section.compatibility === "corrupt"
          );
        })
      : sections;
  const activeDisplayName =
    sections.map(unifiedIndexIdentityName).find((value) => value !== null) ??
    activeItemId;
  if (!loading && error === null && sections.length === 0) return null;
  return (
    <section aria-label="正式索引">
      <h3>正式索引</h3>
      {activeItemId !== null && onBack !== undefined ? (
        <div className="resource-manager__unified-index-toolbar">
          <button
            type="button"
            title="返回正式资源项列表"
            onClick={onBack}
            {...effectAttributes("press_feedback")}
          >
            <ArrowLeft size={15} aria-hidden="true" />
            返回资源项
          </button>
          <strong>{activeDisplayName}</strong>
        </div>
      ) : null}
      {loading ? (
        <p className="resource-manager__detail-empty">正在读取正式索引</p>
      ) : null}
      {error === null ? null : (
        <p className="resource-manager__artifact-error" role="alert">
          {error}
        </p>
      )}
      {visibleSections.length === 0 ? null : (
        <div className="resource-manager__unified-index-facts">
          {activeItemId === null ? <h4>资源包事实</h4> : null}
          {visibleSections.map((section) => (
            <ResourceUnifiedIndexSectionFacts
              key={`${section.record_id}-${section.publication_revision}`}
              section={section}
            />
          ))}
        </div>
      )}
      {showItemDirectory ? (
        <>
          <h4 className="resource-manager__unified-index-directory-title">
            资源项目录
          </h4>
          <div className="resource-manager__unified-index-items">
            {items.map((item) => (
              <article key={item.itemId}>
                <div>
                  <strong>{item.displayName}</strong>
                  <span>
                    {item.classificationId ?? "未标注分类"} ·{" "}
                    {unifiedIndexRelationLabel(item.relation)} ·{" "}
                    {item.sectionCount} 个正式分段 · {item.sourceCount} 个源
                  </span>
                  {item.sourceRefs.length === 0 ? null : (
                    <span title={item.sourceRefs.join("\n")}>
                      {item.sourceRefs[0]}
                      {item.sourceRefs.length > 1
                        ? ` 等 ${item.sourceRefs.length} 个位置`
                        : ""}
                    </span>
                  )}
                </div>
                <span>
                  {unifiedIndexCompatibilityLabel(item.compatibility)}
                </span>
                <button
                  type="button"
                  title={`查看 ${item.displayName} 的正式索引`}
                  aria-label={`查看 ${item.displayName} 的正式索引`}
                  onClick={() => onSelectItem?.(item.itemId)}
                  {...effectAttributes("press_feedback")}
                >
                  <Eye size={15} aria-hidden="true" />
                </button>
              </article>
            ))}
          </div>
        </>
      ) : null}
    </section>
  );
}

export function ResourceDetailDialog({
  resource: initialResource,
  itemId,
  onViewItem,
  workspaceId,
  runtime,
  factFieldDefinitions,
  classificationDefinitions,
  factPatchBusy,
  reviewMode = false,
  reviewReadOnly = false,
  reviewSearchDiagnostics,
  reviewDraftItem,
  onReviewClassificationChange,
  onReviewFieldChange,
  onReviewFieldReset,
  onFactPatch,
  onFactRerun,
  factRerunDisabledReason = null,
  onIndexingNoteSubmit,
  onInvalidCredentialAction,
  onResourceUpdated,
  onClose,
}: Readonly<{
  resource: ResourceManagerResourceInfo;
  itemId: string | null;
  onViewItem?: ((itemId: string) => void) | undefined;
  workspaceId: string | null;
  runtime: ResourceManagerRuntimePort;
  factFieldDefinitions: readonly ResourceFactFieldDefinition[];
  classificationDefinitions: readonly ResourceIndexClassificationDefinition[];
  factPatchBusy: boolean;
  reviewMode?: boolean;
  reviewReadOnly?: boolean;
  reviewSearchDiagnostics?: ResourceIndexReviewSearchDiagnostics | null;
  reviewDraftItem?: ResourceReviewDraftItem | undefined;
  onReviewClassificationChange?:
    | ((itemId: string, classificationId: string | null) => void)
    | undefined;
  onReviewFieldChange?:
    | ((
        itemId: string | null,
        fieldId: string,
        fieldDraft: ResourceReviewFieldDraft,
      ) => void)
    | undefined;
  onReviewFieldReset?:
    | ((itemId: string | null, fieldId: string) => void)
    | undefined;
  onFactPatch: (
    fieldOverrides: ResourceIndexFactOverridePatch[],
    classificationOverrides: ResourceIndexClassificationOverridePatch[],
  ) => Promise<ResourceIndexFactPatchResult>;
  onFactRerun?:
    | ((item: ResourceManagerResourceItem) => Promise<void>)
    | undefined;
  factRerunDisabledReason?: string | null;
  onIndexingNoteSubmit:
    | ((request: ResourceItemIndexingNoteUpdateRequest) => Promise<void>)
    | undefined;
  onInvalidCredentialAction?:
    | ((action: "delete" | "replace_empty") => void)
    | undefined;
  onResourceUpdated?:
    | ((
        resource: ResourceManagerResourceInfo,
        baseCatalogGeneration: number,
        catalogGeneration: number,
      ) => void)
    | undefined;
  onClose: () => void;
}>) {
  const detailBinding = `local-detail:${workspaceId}:${initialResource.entry_id}:${itemId ?? "package"}`;
  const handoff = useResourceDetailHandoff(detailBinding);
  const [localDetail, setLocalDetail] = useState<Awaited<
    ReturnType<ResourceManagerRuntimePort["getLocalDetail"]>
  > | null>(null);
  const [localDetailLoading, setLocalDetailLoading] = useState(false);
  const [localDetailError, setLocalDetailError] = useState<string | null>(null);
  const [localDetailReload, setLocalDetailReload] = useState(0);
  const localDetailRequestSequence = useRef(0);
  const [userDisplayNameDraft, setUserDisplayNameDraft] = useState("");
  const [userTagsDraft, setUserTagsDraft] = useState("");
  const [iconChange, setIconChange] =
    useState<ResourceManagerItemIconChange | null>(null);
  const iconChangeRef = useRef<ResourceManagerItemIconChange | null>(null);
  iconChangeRef.current = iconChange;
  const iconPickerSequence = useRef(0);
  const [iconPickerBusy, setIconPickerBusy] = useState(false);
  const [userMetadataSaving, setUserMetadataSaving] = useState(false);
  const [userMetadataFeedback, setUserMetadataFeedback] = useState<
    string | null
  >(null);

  const setPendingIconChange = useCallback(
    (next: ResourceManagerItemIconChange | null): void => {
      const previous = iconChangeRef.current;
      iconChangeRef.current = next;
      setIconChange(next);
      if (
        previous?.kind === "picker_item_ref" &&
        (next?.kind !== "picker_item_ref" ||
          next.item_ref !== previous.item_ref)
      ) {
        void releaseSystemFileReferences([previous.item_ref]).catch(
          () => undefined,
        );
      }
    },
    [],
  );

  useEffect(
    () => () => {
      const pending = iconChangeRef.current;
      if (pending?.kind === "picker_item_ref") {
        void releaseSystemFileReferences([pending.item_ref]).catch(
          () => undefined,
        );
      }
    },
    [],
  );
  const localDetailIdentityKey =
    itemId === null
      ? null
      : resourceLocalDetailIdentityKey(initialResource.entry_id, itemId);
  const localDetailIdentityKeyRef = useRef(localDetailIdentityKey);
  localDetailIdentityKeyRef.current = localDetailIdentityKey;
  const resource = localDetail?.resource ?? initialResource;
  const selectedItem =
    itemId === null
      ? null
      : (resource.items.find((item) => item.item_id === itemId) ?? null);
  const selectedIdentity =
    selectedItem === null ? null : resourceItemIdentity(resource, selectedItem);
  const selectedUserMetadata =
    selectedItem === null
      ? null
      : (localDetail?.user_metadata_by_item_id[selectedItem.item_id] ?? null);
  const selectedIconDescriptor =
    selectedItem === null
      ? null
      : resourceItemIconDescriptor(
          null,
          localDetail?.icon_descriptors_by_item_id?.[selectedItem.item_id],
        );
  const selectedDisplayName =
    selectedUserMetadata?.display_name?.trim() || selectedIdentity?.displayName;
  const visibleItems =
    selectedItem === null
      ? itemId === null
        ? resource.items
        : []
      : [selectedItem];
  const singleItemDetail = !reviewMode && itemId !== null;
  const visibleArtifacts =
    itemId === null
      ? resource.artifact_refs
      : resource.artifact_refs.filter(
          (reference) => reference.item_id === itemId,
        );
  const visibleOrphanedArtifacts =
    itemId === null
      ? resource.orphaned_artifacts
      : resource.orphaned_artifacts.filter(
          (orphan) => orphan.reference.item_id === itemId,
        );
  const [artifactDocument, setArtifactDocument] =
    useState<ResourceIndexArtifactDocument | null>(null);
  const [artifactLoadingId, setArtifactLoadingId] = useState<string | null>(
    null,
  );
  const [artifactError, setArtifactError] = useState<string | null>(null);
  const artifactRequestSequence = useRef(0);
  const [unifiedIndexView, setUnifiedIndexView] =
    useState<ResourceIndexView | null>(null);
  const [unifiedIndexLoading, setUnifiedIndexLoading] = useState(false);
  const [unifiedIndexError, setUnifiedIndexError] = useState<string | null>(
    null,
  );
  const unifiedIndexRequestSequence = useRef(0);
  const [directIndexItemId, setDirectIndexItemId] = useState<string | null>(
    null,
  );
  const unifiedIndexItemId = itemId ?? directIndexItemId;
  const persistedIndexingNote =
    reviewMode && reviewDraftItem?.indexingNoteTouched === true
      ? (reviewDraftItem.indexingNote ?? "")
      : selectedItem === null
        ? ""
        : resourceItemIndexingNote(selectedItem);
  const [indexingNoteDraft, setIndexingNoteDraft] = useState(
    persistedIndexingNote,
  );
  const [indexingNoteSaving, setIndexingNoteSaving] = useState(false);
  const [indexingNoteFeedback, setIndexingNoteFeedback] = useState<
    string | null
  >(null);
  const indexingNoteValid = resourceItemIndexingNoteIsValid(indexingNoteDraft);
  const indexingNoteChanged = indexingNoteDraft !== persistedIndexingNote;

  // biome-ignore lint/correctness/useExhaustiveDependencies: localDetailReload deliberately reloads the selected local detail.
  useEffect(() => {
    const sequence = localDetailRequestSequence.current + 1;
    localDetailRequestSequence.current = sequence;
    const sessionToken =
      localDetailIdentityKey === null
        ? null
        : { identityKey: localDetailIdentityKey, generation: sequence };
    setLocalDetail(null);
    setLocalDetailError(null);
    setUserMetadataFeedback(null);
    setUserDisplayNameDraft("");
    setUserTagsDraft("");
    setPendingIconChange(null);
    if (reviewMode || itemId === null) {
      setLocalDetailLoading(false);
      return;
    }
    setLocalDetailLoading(true);
    void runtime
      .getLocalDetail({ entry_id: initialResource.entry_id })
      .then((result) => {
        if (
          sessionToken === null ||
          !resourceLocalDetailSessionAccepts(
            sessionToken,
            localDetailIdentityKeyRef.current ?? "",
            localDetailRequestSequence.current,
          )
        ) {
          return;
        }
        if (
          result.resource.entry_id !== initialResource.entry_id ||
          !result.resource.items.some((item) => item.item_id === itemId)
        ) {
          throw new Error("resource.manager_local_detail_response_mismatch");
        }
        const metadata = result.user_metadata_by_item_id[itemId] ?? null;
        setLocalDetail(result);
        setUserDisplayNameDraft(metadata?.display_name ?? "");
        setUserTagsDraft(metadata?.tags.join("\n") ?? "");
      })
      .catch((cause: unknown) => {
        if (
          sessionToken === null ||
          !resourceLocalDetailSessionAccepts(
            sessionToken,
            localDetailIdentityKeyRef.current ?? "",
            localDetailRequestSequence.current,
          )
        ) {
          return;
        }
        setLocalDetailError(
          runtimeErrorText(cause, "本地资源项展示信息读取失败"),
        );
      })
      .finally(() => {
        if (localDetailRequestSequence.current === sequence) {
          setLocalDetailLoading(false);
        }
      });
    return () => {
      if (localDetailRequestSequence.current === sequence) {
        localDetailRequestSequence.current += 1;
      }
    };
  }, [
    initialResource.entry_id,
    itemId,
    localDetailIdentityKey,
    localDetailReload,
    reviewMode,
    runtime,
    setPendingIconChange,
  ]);

  const normalizedUserDisplayName = userDisplayNameDraft.trim() || null;
  const normalizedUserTags = uniqueStrings(
    userTagsDraft
      .split(/[\n,，]/u)
      .map((tag) => tag.trim())
      .filter((tag) => tag !== ""),
  );
  const userMetadataChanged =
    localDetail !== null &&
    selectedItem !== null &&
    (normalizedUserDisplayName !==
      (selectedUserMetadata?.display_name ?? null) ||
      normalizedUserTags.join("\n") !==
        (selectedUserMetadata?.tags ?? []).join("\n") ||
      iconChange !== null);
  const userMetadataValid =
    (normalizedUserDisplayName === null ||
      (!normalizedUserDisplayName.includes("\0") &&
        new TextEncoder().encode(normalizedUserDisplayName).byteLength <=
          255)) &&
    normalizedUserTags.length <= 128 &&
    normalizedUserTags.every(
      (tag) =>
        !tag.includes("\0") && new TextEncoder().encode(tag).byteLength <= 64,
    );

  const localDetailHasExternalUpdate =
    localDetail !== null &&
    (initialResource.record_revision !== localDetail.resource.record_revision ||
      initialResource.credential_revision !==
        localDetail.resource.credential_revision);

  function reloadLocalDetail(): void {
    if (localDetailLoading || userMetadataSaving) return;
    if (
      userMetadataChanged &&
      !window.confirm("当前展示信息尚未保存。确认放弃草稿并刷新详情吗？")
    ) {
      return;
    }
    setLocalDetailReload((value) => value + 1);
  }

  async function chooseItemIcon(): Promise<void> {
    if (
      selectedItem === null ||
      localDetail === null ||
      userMetadataSaving ||
      iconPickerBusy
    ) {
      return;
    }
    const sequence = iconPickerSequence.current + 1;
    iconPickerSequence.current = sequence;
    setIconPickerBusy(true);
    try {
      const selection = await selectSystemFiles({
        request_id: `resource-manager-item-icon-${sequence}`,
        purpose: "resource.manager_item_icon",
        mode: "files",
        multiple: false,
        recursive: false,
        title: "选择资源项图标",
        filters: [
          {
            name: "图片",
            extensions: ["gif", "jpeg", "jpg", "png", "webp"],
          },
        ],
      });
      if (selection.status === "cancelled") return;
      const picked = selection.items[0];
      if (picked === undefined || picked.kind !== "file") {
        throw new Error("resource.manager_item_icon_selection_invalid");
      }
      setPendingIconChange({
        kind: "picker_item_ref",
        item_ref: picked.item_ref,
      });
      setUserMetadataFeedback(null);
    } catch (cause) {
      setUserMetadataFeedback(runtimeErrorText(cause, "资源项图标选择失败"));
    } finally {
      if (iconPickerSequence.current === sequence) setIconPickerBusy(false);
    }
  }

  async function saveUserMetadata() {
    if (
      localDetail === null ||
      selectedItem === null ||
      localDetailIdentityKey === null ||
      userMetadataSaving ||
      !userMetadataChanged ||
      !userMetadataValid
    ) {
      return;
    }
    const sessionToken = {
      identityKey: localDetailIdentityKey,
      generation: localDetailRequestSequence.current,
    };
    const targetEntryId = resource.entry_id;
    const targetItemId = selectedItem.item_id;
    const baseCatalogGeneration = localDetail.catalog_generation;
    setUserMetadataSaving(true);
    setUserMetadataFeedback(null);
    try {
      const result = await runtime.updateLocalItemUserMetadata({
        entry_id: targetEntryId,
        item_id: targetItemId,
        expected_catalog_generation: localDetail.catalog_generation,
        expected_record_revision: resource.record_revision,
        expected_credential_revision: resource.credential_revision,
        user_metadata: {
          display_name: normalizedUserDisplayName,
          tags: [...normalizedUserTags],
          icon_source_path: null,
        },
        icon_change: iconChange ?? { kind: "keep" },
      });
      if (
        !resourceLocalDetailSessionAccepts(
          sessionToken,
          localDetailIdentityKeyRef.current ?? "",
          localDetailRequestSequence.current,
        )
      ) {
        return;
      }
      if (
        result.resource.entry_id !== targetEntryId ||
        !result.resource.items.some((item) => item.item_id === targetItemId)
      ) {
        throw new Error("resource.manager_local_metadata_response_mismatch");
      }
      const metadata = result.user_metadata_by_item_id[targetItemId] ?? null;
      setLocalDetail(result);
      setUserDisplayNameDraft(metadata?.display_name ?? "");
      setUserTagsDraft(metadata?.tags.join("\n") ?? "");
      setPendingIconChange(null);
      setUserMetadataFeedback("展示信息已保存");
      onResourceUpdated?.(
        result.resource,
        baseCatalogGeneration,
        result.catalog_generation,
      );
    } catch (cause: unknown) {
      if (
        !resourceLocalDetailSessionAccepts(
          sessionToken,
          localDetailIdentityKeyRef.current ?? "",
          localDetailRequestSequence.current,
        )
      ) {
        return;
      }
      setUserMetadataFeedback(
        runtimeErrorText(cause, "展示信息保存失败，请刷新详情后重试"),
      );
    } finally {
      if (
        resourceLocalDetailSessionAccepts(
          sessionToken,
          localDetailIdentityKeyRef.current ?? "",
          localDetailRequestSequence.current,
        )
      ) {
        setUserMetadataSaving(false);
      }
    }
  }

  async function saveIndexingNote(item: ResourceManagerResourceItem) {
    if (
      onIndexingNoteSubmit === undefined ||
      !indexingNoteChanged ||
      !indexingNoteValid
    ) {
      return;
    }
    setIndexingNoteSaving(true);
    setIndexingNoteFeedback(null);
    try {
      await onIndexingNoteSubmit(
        resourceItemIndexingNoteUpdateRequest(
          resource,
          item,
          indexingNoteDraft,
        ),
      );
      setIndexingNoteFeedback(
        reviewMode
          ? "已加入本轮审核草稿；保存审核结果后生效"
          : "索引补充要求已保存",
      );
    } catch {
      setIndexingNoteFeedback(
        reviewMode
          ? "保存失败，补充要求未加入本轮审核草稿"
          : "保存失败，补充要求未写入资源索引",
      );
    } finally {
      setIndexingNoteSaving(false);
    }
  }

  useEffect(
    () => () => {
      artifactRequestSequence.current += 1;
    },
    [],
  );

  useEffect(() => {
    const sequence = unifiedIndexRequestSequence.current + 1;
    unifiedIndexRequestSequence.current = sequence;
    setUnifiedIndexView(null);
    setUnifiedIndexError(null);
    if (reviewMode || resource.index_document_revision === null) {
      setUnifiedIndexLoading(false);
      return;
    }
    setUnifiedIndexLoading(true);
    void runtime
      .readIndex({
        resource_id: resource.resource_id,
        item_id: unifiedIndexItemId,
        stage_filter: null,
        view_mode: "current_projection",
      })
      .then((view) => {
        if (unifiedIndexRequestSequence.current !== sequence) return;
        if (
          view.resource_id !== resource.resource_id ||
          view.item_id !== unifiedIndexItemId
        ) {
          throw new Error("resource.index_read.response_mismatch");
        }
        setUnifiedIndexView(view);
      })
      .catch((error: unknown) => {
        if (unifiedIndexRequestSequence.current !== sequence) return;
        setUnifiedIndexError(indexReadErrorLabel(error));
      })
      .finally(() => {
        if (unifiedIndexRequestSequence.current === sequence) {
          setUnifiedIndexLoading(false);
        }
      });
    return () => {
      if (unifiedIndexRequestSequence.current === sequence) {
        unifiedIndexRequestSequence.current += 1;
      }
    };
  }, [
    resource.index_document_revision,
    resource.resource_id,
    reviewMode,
    runtime,
    unifiedIndexItemId,
  ]);

  const readArtifact = useCallback(
    async (reference: ResourceIndexArtifactRef) => {
      if (reference.availability !== "embedded") return;
      if (workspaceId === null) {
        setArtifactError("当前工作区不可用，无法读取资料正文");
        return;
      }
      const sequence = artifactRequestSequence.current + 1;
      artifactRequestSequence.current = sequence;
      setArtifactDocument(null);
      setArtifactError(null);
      setArtifactLoadingId(reference.artifact_id);
      try {
        const result = await runtime.readIndexArtifact({
          workspace_id: workspaceId,
          entry_id: resource.entry_id,
          artifact_id: reference.artifact_id,
        });
        if (artifactRequestSequence.current !== sequence) return;
        if (
          result.artifact.reference.artifact_id !== reference.artifact_id ||
          result.artifact.reference.availability !== "embedded"
        ) {
          throw new Error("resource.index_artifact_response_mismatch");
        }
        setArtifactDocument(result.artifact);
      } catch (nextError) {
        if (artifactRequestSequence.current !== sequence) return;
        setArtifactError(indexArtifactReadErrorLabel(nextError));
      } finally {
        if (artifactRequestSequence.current === sequence) {
          setArtifactLoadingId(null);
        }
      }
    },
    [resource.entry_id, runtime, workspaceId],
  );

  const closeArtifact = useCallback(() => {
    artifactRequestSequence.current += 1;
    setArtifactDocument(null);
    setArtifactLoadingId(null);
    setArtifactError(null);
  }, []);

  return (
    <>
    {handoff.suspended ? <ResourceDetailResumeButton onRestore={() => { handoff.restore(detailBinding); }} /> : null}
    <div className="resource-manager__modal-layer" style={handoff.suspended ? { display: "none" } : undefined}>
      <section
        className="resource-manager__detail-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="resource-detail-title"
      >
        <header>
          <div>
            <Database size={19} aria-hidden="true" />
            <div>
              <h2 id="resource-detail-title">
                {selectedDisplayName ?? resource.package_name}
              </h2>
              <span>
                {selectedItem === null
                  ? resource.package_name
                  : `${resource.package_name} · ${resourceItemContainmentLabel(selectedItem)}`}
              </span>
            </div>
          </div>
          <button
            type="button"
            title="关闭"
            aria-label="关闭"
            disabled={userMetadataSaving || indexingNoteSaving || factPatchBusy}
            onClick={onClose}
            {...effectAttributes("press_feedback")}
          >
            <X size={18} aria-hidden="true" />
          </button>
        </header>
        <div className="resource-manager__detail-content">
          {itemId === null && !reviewMode ? (
            <section>
              <h3>资源包</h3>
              <dl className="resource-manager__detail-grid">
                <dt>索引状态</dt>
                <dd>{resourceManagerSourceStatusLabel(resource)}</dd>
                <dt>是否最新</dt>
                <dd>{freshnessLabel(resource.is_latest)}</dd>
                <dt>资源包总大小</dt>
                <dd>{formatSize(resource.total_size_bytes)}</dd>
                <dt>资源项数</dt>
                <dd>{resource.items.length}</dd>
              </dl>
              {onInvalidCredentialAction === undefined ||
              !resourceManagerCanDeleteInvalidCredential(resource) ? null : (
                <div className="resource-manager__credential-actions">
                  <button
                    type="button"
                    disabled={factPatchBusy}
                    title="删除这一个错误资源凭证及其资源目录记录"
                    onClick={() => onInvalidCredentialAction("delete")}
                    {...effectAttributes("press_feedback")}
                  >
                    <Trash2 size={16} aria-hidden="true" />
                    删除错误凭证
                  </button>
                  {resourceManagerCanReplaceInvalidCredential(resource) ? (
                    <button
                      type="button"
                      disabled={factPatchBusy}
                      title="保留资源身份，并用全新空白凭证覆写这一个错误文件"
                      onClick={() => onInvalidCredentialAction("replace_empty")}
                      {...effectAttributes("press_feedback")}
                    >
                      <ListRestart size={16} aria-hidden="true" />
                      覆写为空白凭证
                    </button>
                  ) : null}
                </div>
              )}
            </section>
          ) : null}
          {!reviewMode && selectedItem !== null && itemId !== null ? (
            <section className="resource-manager__user-metadata resource-manager__user-metadata--first">
              <header>
                <strong>展示信息</strong>
                <div className="resource-manager__user-metadata-controls">
                  {localDetailHasExternalUpdate ? (
                    <span role="status">目录版本已更新</span>
                  ) : null}
                  <button
                    type="button"
                    title="刷新展示信息"
                    aria-label="刷新展示信息"
                    disabled={localDetailLoading || userMetadataSaving}
                    onClick={reloadLocalDetail}
                    {...effectAttributes("press_feedback")}
                  >
                    {localDetailLoading ? (
                      <LoaderCircle
                        className="is-spinning"
                        size={13}
                        aria-hidden="true"
                      />
                    ) : (
                      <RefreshCw size={13} aria-hidden="true" />
                    )}
                  </button>
                </div>
              </header>
              {localDetailError === null ? null : (
                <div className="resource-manager__user-metadata-error">
                  <span role="alert">{localDetailError}</span>
                  <button
                    type="button"
                    title="重新读取展示信息"
                    onClick={reloadLocalDetail}
                    {...effectAttributes("press_feedback")}
                  >
                    <RefreshCw size={13} aria-hidden="true" />
                    重试
                  </button>
                </div>
              )}
              {localDetail === null ? (
                <p className="resource-manager__detail-empty" role="status">
                  正在读取展示信息
                </p>
              ) : (
                <>
                  <div className="resource-manager__user-metadata-fields">
                    <div className="resource-manager__user-metadata-icon-field">
                      <span>资源项图标</span>
                      <div className="resource-manager__user-metadata-icon-controls">
                        <ResourceItemIcon
                          descriptor={
                            selectedIconDescriptor ??
                            resourceItemIconDescriptor(null)
                          }
                          runtime={runtime}
                          entryId={resource.entry_id}
                          itemId={selectedItem.item_id}
                          size={32}
                          refreshKey={localDetailReload}
                        />
                        <button
                          type="button"
                          title="更换资源项图标"
                          aria-label={`更换 ${selectedIdentity?.displayName ?? selectedItem.item_id} 的资源项图标`}
                          disabled={
                            userMetadataSaving ||
                            localDetailLoading ||
                            iconPickerBusy
                          }
                          onClick={() => void chooseItemIcon()}
                          {...effectAttributes("press_feedback")}
                        >
                          <ImagePlus size={14} aria-hidden="true" />
                        </button>
                        <button
                          type="button"
                          title="清除资源项图标"
                          aria-label={`清除 ${selectedIdentity?.displayName ?? selectedItem.item_id} 的资源项图标`}
                          disabled={
                            userMetadataSaving ||
                            localDetailLoading ||
                            iconPickerBusy ||
                            (iconChange?.kind !== "picker_item_ref" &&
                              iconChange?.kind !== "clear" &&
                              !(
                                selectedIconDescriptor ??
                                resourceItemIconDescriptor(null)
                              ).has_custom_icon)
                          }
                          onClick={() =>
                            setPendingIconChange({ kind: "clear" })
                          }
                          {...effectAttributes("press_feedback")}
                        >
                          <Eraser size={14} aria-hidden="true" />
                        </button>
                      </div>
                    </div>
                    <label>
                      <span>展示名称</span>
                      <input
                        value={userDisplayNameDraft}
                        maxLength={255}
                        disabled={userMetadataSaving}
                        placeholder={`跟随正式名称：${selectedIdentity?.displayName ?? selectedItem.item_id}`}
                        onChange={(event) =>
                          setUserDisplayNameDraft(event.currentTarget.value)
                        }
                      />
                    </label>
                    <label>
                      <span>人工标签</span>
                      <textarea
                        rows={3}
                        value={userTagsDraft}
                        disabled={userMetadataSaving}
                        placeholder="每行一个标签"
                        onChange={(event) =>
                          setUserTagsDraft(event.currentTarget.value)
                        }
                      />
                    </label>
                  </div>
                  <dl className="resource-manager__detail-grid">
                    <dt>正式名称</dt>
                    <dd>
                      {selectedIdentity?.displayName ?? selectedItem.item_id}
                    </dd>
                    <dt>正式标签</dt>
                    <dd>
                      {selectedItem.llm_semantics.tags.join("、") || "暂无"}
                    </dd>
                  </dl>
                  <div className="resource-manager__user-metadata-actions">
                    <button
                      type="button"
                      disabled={
                        userMetadataSaving ||
                        !userMetadataChanged ||
                        !userMetadataValid
                      }
                      title={
                        userMetadataValid
                          ? "保存展示信息"
                          : "名称最多 255 字节，标签最多 128 个且每项最多 64 字节"
                      }
                      onClick={() => void saveUserMetadata()}
                      {...effectAttributes("press_feedback")}
                    >
                      <Save size={14} aria-hidden="true" />
                      {userMetadataSaving ? "正在保存" : "保存"}
                    </button>
                  </div>
                  {userMetadataFeedback === null ? null : (
                    <p
                      className="resource-manager__user-metadata-feedback"
                      role={
                        userMetadataFeedback === "展示信息已保存"
                          ? "status"
                          : "alert"
                      }
                    >
                      {userMetadataFeedback}
                    </p>
                  )}
                </>
              )}
            </section>
          ) : null}
          {reviewMode ? null : (
            <ResourceUnifiedIndexFacts
              view={unifiedIndexView}
              loading={unifiedIndexLoading}
              error={unifiedIndexError}
              selectedItemId={unifiedIndexItemId}
              {...(itemId === null
                ? { onSelectItem: setDirectIndexItemId }
                : {})}
              {...(itemId === null && directIndexItemId !== null
                ? { onBack: () => setDirectIndexItemId(null) }
                : {})}
            />
          )}
          <section
            className={
              visibleArtifacts.length === 0 &&
              visibleOrphanedArtifacts.length === 0
                ? "resource-manager__detail-section--empty"
                : undefined
            }
          >
            <h3>索引资料</h3>
            <ResourceIndexArtifacts
              artifacts={visibleArtifacts}
              orphanedArtifacts={visibleOrphanedArtifacts}
              items={visibleItems}
              loadingArtifactId={artifactLoadingId}
              error={artifactError}
              onRead={(reference) => void readArtifact(reference)}
            />
          </section>
          <ResourceStageFacts
            key={`${resource.entry_id}-${resource.index_stage.fact_snapshot?.revision ?? 0}`}
            resource={resource}
            itemId={itemId}
            factFieldDefinitions={factFieldDefinitions}
            busy={factPatchBusy || reviewReadOnly}
            onPatch={onFactPatch}
            reviewMode={reviewMode}
            reviewFieldDrafts={reviewDraftItem?.fieldDrafts}
            onReviewFieldChange={onReviewFieldChange}
            onReviewFieldReset={onReviewFieldReset}
          />
          {reviewMode ? (
            <ResourceReviewSearchDiagnostics
              diagnostics={reviewSearchDiagnostics}
              targetItemId={itemId}
              fieldDefinitions={factFieldDefinitions}
            />
          ) : null}
          {itemId === null ? (
            <section>
              <h3>资源包结构</h3>
              <dl className="resource-manager__detail-grid">
                <dt>资源边界</dt>
                <dd>{resource.script_facts.boundary_kind}</dd>
                <dt>主要入口</dt>
                <dd>{resource.script_facts.primary_entry_ref}</dd>
              </dl>
            </section>
          ) : null}
          <section
            className={
              singleItemDetail
                ? "resource-manager__resource-items resource-manager__resource-items--single"
                : "resource-manager__resource-items"
            }
          >
            <h3>资源项</h3>
            {visibleItems.length === 0 ? (
              <p className="resource-manager__detail-empty">尚未形成资源项</p>
            ) : (
              <div
                className={`resource-manager__item-list${
                  singleItemDetail ? " resource-manager__item-list--single" : ""
                }`}
              >
                {visibleItems.map((item) => {
                  const identity =
                    reviewMode && reviewDraftItem?.itemId === item.item_id
                      ? resourceItemIdentityWithReviewDraft(
                          resource,
                          item,
                          reviewDraftItem,
                        )
                      : resourceItemIdentity(resource, item);
                  const classificationFact =
                    resource.index_stage.fact_snapshot?.classifications.find(
                      (classification) =>
                        classification.item_id === item.item_id,
                    ) ?? null;
                  const generatedClassification =
                    classificationFact?.generated ?? null;
                  const indexedClassificationId = resourceItemClassification(
                    resource,
                    item.item_id,
                  );
                  const draftClassificationApplies =
                    reviewDraftItem?.itemId === item.item_id &&
                    reviewDraftItem.classificationTouched;
                  const detailClassificationId = draftClassificationApplies
                    ? (reviewDraftItem.classificationId ?? "")
                    : (indexedClassificationId ?? "");
                  const legacyClassification =
                    detailClassificationId !== "" &&
                    !classificationDefinitions.some(
                      (definition) =>
                        definition.classification_id === detailClassificationId,
                    );
                  return (
                    <article
                      key={item.item_id}
                      className={`resource-manager__item${
                        singleItemDetail
                          ? " resource-manager__item--expanded"
                          : ""
                      }`}
                    >
                      <header>
                        <strong>{identity.displayName}</strong>
                        <span>{resourceItemContainmentLabel(item)}</span>
                        {onViewItem !== undefined && <button type="button" className="resource-manager__item-index-action"
                          title={`查看 ${identity.displayName} 的索引详情`} aria-label={`查看 ${identity.displayName} 的索引详情`}
                          onClick={() => onViewItem(item.item_id)}><Eye size={16} aria-hidden="true" /></button>}
                      </header>
                      {reviewMode ||
                      item.llm_semantics.description === null ? null : (
                        <p>{item.llm_semantics.description}</p>
                      )}
                      {!reviewMode ? (
                        <ResourceItemFactRerunAction
                          resource={resource}
                          item={item}
                          busy={factPatchBusy}
                          disabledReason={factRerunDisabledReason}
                          onRerun={
                            onFactRerun === undefined
                              ? undefined
                              : () => void onFactRerun(item)
                          }
                        />
                      ) : null}
                      {reviewMode ? (
                        <div className="resource-manager__review-detail">
                          <div className="resource-manager__review-detail-classification">
                            <label>
                              <span>分类</span>
                              <select
                                value={detailClassificationId}
                                disabled={factPatchBusy || reviewReadOnly}
                                onChange={(event) =>
                                  onReviewClassificationChange?.(
                                    item.item_id,
                                    event.currentTarget.value === ""
                                      ? null
                                      : event.currentTarget.value,
                                  )
                                }
                              >
                                <option value="">待填写</option>
                                {legacyClassification ? (
                                  <option value={detailClassificationId}>
                                    {detailClassificationId}
                                  </option>
                                ) : null}
                                {classificationDefinitions.map((definition) => (
                                  <option
                                    key={definition.classification_id}
                                    value={definition.classification_id}
                                  >
                                    {definition.display_name}
                                  </option>
                                ))}
                              </select>
                            </label>
                            <button
                              type="button"
                              title="将当前分类设为待填写"
                              aria-label={`将 ${identity.displayName} 的分类设为待填写`}
                              disabled={factPatchBusy || reviewReadOnly}
                              onClick={() =>
                                onReviewClassificationChange?.(
                                  item.item_id,
                                  null,
                                )
                              }
                              {...effectAttributes("press_feedback")}
                            >
                              <Trash2 size={14} aria-hidden="true" />
                            </button>
                            {legacyClassification ? (
                              <span className="resource-index-review__legacy">
                                分类不是最新版
                              </span>
                            ) : null}
                          </div>
                          <ResourceClassificationEvidence
                            classification={generatedClassification}
                          />
                        </div>
                      ) : null}
                      <section className="resource-manager__item-technical">
                        <h4>技术事实</h4>
                        <dl className="resource-manager__detail-grid">
                          <dt>格式与大小</dt>
                          <dd>{resourceItemTechnicalSummary(item)}</dd>
                        </dl>
                      </section>
                      {selectedItem?.item_id === item.item_id ? (
                        <section className="resource-manager__item-indexing-note">
                          <label>
                            <span>索引补充要求</span>
                            <textarea
                              rows={4}
                              value={indexingNoteDraft}
                              disabled={factPatchBusy}
                              aria-invalid={!indexingNoteValid}
                              onChange={(event) =>
                                setIndexingNoteDraft(event.currentTarget.value)
                              }
                            />
                          </label>
                          <div className="resource-manager__item-indexing-note-actions">
                            <button
                              type="button"
                              disabled={
                                factPatchBusy ||
                                indexingNoteSaving ||
                                !indexingNoteChanged ||
                                !indexingNoteValid ||
                                onIndexingNoteSubmit === undefined
                              }
                              title={
                                indexingNoteValid
                                  ? reviewMode
                                    ? "加入本轮审核草稿"
                                    : "保存索引补充要求"
                                  : "补充要求不能包含 NUL，且不得超过 8192 字节"
                              }
                              onClick={() => void saveIndexingNote(item)}
                              {...effectAttributes("press_feedback")}
                            >
                              <Save size={14} aria-hidden="true" />
                              {indexingNoteSaving
                                ? "正在保存"
                                : reviewMode
                                  ? "加入审核草稿"
                                  : "保存要求"}
                            </button>
                          </div>
                          {indexingNoteFeedback === null ? null : (
                            <p
                              className="resource-manager__item-indexing-note-feedback"
                              role={
                                indexingNoteFeedback.startsWith("保存失败")
                                  ? "alert"
                                  : "status"
                              }
                            >
                              {indexingNoteFeedback}
                            </p>
                          )}
                        </section>
                      ) : null}
                      {reviewMode ||
                      Object.keys(item.llm_semantics.pipeline_fields).length ===
                        0 ? null : (
                        <>
                          <ResourcePipelineFields
                            values={item.llm_semantics.pipeline_fields}
                            title="旧版兼容字段（只读）"
                          />
                        </>
                      )}
                    </article>
                  );
                })}
              </div>
            )}
          </section>
        </div>
      </section>
      {artifactDocument === null ? null : (
        <ResourceIndexArtifactBodyDialog
          artifact={artifactDocument}
          sourceKey={`resource-artifact:${workspaceId}:${resource.entry_id}:${artifactDocument.reference.artifact_id}`}
          onOpened={() => { handoff.suspend(detailBinding); }}
          onClose={closeArtifact}
        />
      )}
    </div>
    </>
  );
}

export function ResourceIndexArtifacts({
  artifacts,
  orphanedArtifacts,
  items,
  loadingArtifactId,
  error,
  onRead,
}: Readonly<{
  artifacts: readonly ResourceIndexArtifactRef[];
  orphanedArtifacts: Readonly<
    ResourceManagerResourceInfo["orphaned_artifacts"]
  >;
  items: ReadonlyArray<ResourceManagerResourceInfo["items"][number]>;
  loadingArtifactId: string | null;
  error: string | null;
  onRead: (reference: ResourceIndexArtifactRef) => void;
}>) {
  if (artifacts.length === 0 && orphanedArtifacts.length === 0) {
    return (
      <p className="resource-manager__detail-empty">当前索引没有独立资料工件</p>
    );
  }
  const itemNames = new Map(
    items.map((item) => [
      item.item_id,
      item.llm_semantics.name ?? item.item_id,
    ]),
  );
  const orphanedArtifactIds = new Set(
    orphanedArtifacts.map((orphan) => orphan.reference.artifact_id),
  );
  const visibleArtifacts = [
    ...artifacts,
    ...orphanedArtifacts.map((orphan) => orphan.reference),
  ].sort((left, right) => left.artifact_id.localeCompare(right.artifact_id));
  return (
    <div className="resource-manager__artifact-list">
      {error === null ? null : (
        <p className="resource-manager__artifact-error" role="alert">
          {error}
        </p>
      )}
      {visibleArtifacts.map((reference) => {
        const loading = loadingArtifactId === reference.artifact_id;
        const orphaned = orphanedArtifactIds.has(reference.artifact_id);
        return (
          <article
            key={reference.artifact_id}
            className="resource-manager__artifact"
          >
            <header>
              <div>
                <strong>{reference.title}</strong>
                <span>
                  {resourceIndexArtifactKindLabel(reference.kind)}
                  {" · "}
                  {orphaned
                    ? "资源项已缺失，资料已保留"
                    : reference.item_id === null
                      ? "资源包"
                      : (itemNames.get(reference.item_id) ??
                        `资源项 ${reference.item_id}`)}
                </span>
              </div>
              <span
                className={`resource-manager__artifact-status resource-manager__artifact-status--${reference.availability}`}
              >
                {resourceIndexArtifactAvailabilityLabel(reference.availability)}
              </span>
            </header>
            <p>{reference.lead}</p>
            <div className="resource-manager__artifact-sources">
              <span>来源</span>
              {reference.source_urls.length === 0 ? (
                <span>未附带外部地址</span>
              ) : (
                reference.source_urls.map((url) => (
                  <a
                    key={url}
                    href={url}
                    target="_blank"
                    rel="noreferrer"
                    title={url}
                  >
                    <ExternalLink size={12} aria-hidden="true" />
                    {url}
                  </a>
                ))
              )}
            </div>
            {reference.availability === "embedded" ? (
              <button
                type="button"
                className="resource-manager__artifact-read"
                disabled={loading}
                onClick={() => onRead(reference)}
                {...effectAttributes("press_feedback")}
              >
                {loading ? (
                  <LoaderCircle
                    className="resource-manager__spinner"
                    size={14}
                    aria-hidden="true"
                  />
                ) : (
                  <BookOpenText size={14} aria-hidden="true" />
                )}
                {loading ? "正在读取" : "查看全文"}
              </button>
            ) : reference.availability === "source_only" ? (
              <p className="resource-manager__artifact-note">
                凭证只记录来源信息，没有伪装成本地全文。
              </p>
            ) : (
              <p className="resource-manager__artifact-note">
                正文因资源凭证容量限制未嵌入，可保留来源后重新采集。
              </p>
            )}
          </article>
        );
      })}
    </div>
  );
}

export function ResourceIndexArtifactBodyDialog({
  artifact,
  sourceKey = `resource-artifact:${artifact.reference.artifact_id}`,
  onOpened,
  onClose,
}: Readonly<{
  artifact: ResourceIndexArtifactDocument;
  sourceKey?: string;
  onOpened?: (sourceKey: string) => void;
  onClose: () => void;
}>) {
  return (
    <ResourceFullTextDialog
      title={artifact.reference.title}
      value={formatResourceIndexArtifactBody(artifact)}
      sourceKey={sourceKey}
      sourceKind="artifact"
      {...(onOpened === undefined ? {} : { onOpened })}
      onClose={onClose}
    />
  );
}

export function resourceIndexArtifactAvailabilityLabel(
  availability: ResourceIndexArtifactRef["availability"],
): string {
  switch (availability) {
    case "embedded":
      return "凭证内可读";
    case "source_only":
      return "仅保留来源";
    case "omitted_capacity":
      return "容量未嵌入";
  }
}

function resourceIndexArtifactKindLabel(
  kind: ResourceIndexArtifactRef["kind"],
): string {
  switch (kind) {
    case "long_form_text":
      return "长篇资料";
    case "related_article":
      return "相关论评";
    case "structured_json":
      return "结构化资料";
  }
}

function formatResourceIndexArtifactBody(
  artifact: ResourceIndexArtifactDocument,
): string {
  if (artifact.reference.kind !== "structured_json") return artifact.body;
  try {
    return JSON.stringify(JSON.parse(artifact.body), null, 2);
  } catch {
    return artifact.body;
  }
}

function indexArtifactReadErrorLabel(error: unknown): string {
  return error instanceof DesktopRuntimeError
    ? `资料正文读取失败（${error.code}）`
    : "资料正文读取失败";
}

function indexReadErrorLabel(error: unknown): string {
  return error instanceof DesktopRuntimeError
    ? `正式索引读取失败（${error.code}）`
    : "正式索引读取失败";
}

export function resourceRunProgressByEntry(
  snapshot: ResourceIndexActivityStoreSnapshot,
): ReadonlyMap<string, ResourceManagerIndexRunProgress> {
  const progressByEntry = new Map<string, ResourceManagerIndexRunProgress>();
  const openBatchByEntry = new Map<string, boolean>();
  for (const activity of snapshot.result?.activities ?? []) {
    const openBatch =
      activity.batch.status !== "completed" &&
      activity.batch.status !== "failed" &&
      activity.batch.status !== "cancelled";
    for (const progress of activity.run_progress) {
      const current = progressByEntry.get(progress.entry_id);
      const currentOpenBatch = openBatchByEntry.get(progress.entry_id) ?? false;
      if (
        current === undefined ||
        (openBatch && !currentOpenBatch) ||
        (openBatch === currentOpenBatch &&
          progress.updated_at_unix_ms > current.updated_at_unix_ms)
      ) {
        progressByEntry.set(progress.entry_id, progress);
        openBatchByEntry.set(progress.entry_id, openBatch);
      }
    }
  }
  return progressByEntry;
}

export function resourceManagerImportNotice(report: ResourceManagerScanReport): string {
  const diagnostics = report.import_diagnostics;
  const outcome = diagnostics == null
    ? "目录扫描完成"
    : diagnostics.accepted_credential_count === 0
      ? "本次未引入资源"
      : `本次接受 ${diagnostics.accepted_credential_count} 个资源凭证`;
  return `${outcome}；${scanSummary(report)}`;
}

function scanSummary(report: ResourceManagerScanReport): string {
  const details = [
    `扫描 ${report.scanned_directory_count} 个文件夹`,
    `新增或更新 ${report.changed_resource_count} 个资源包`,
  ];
  if (report.unchanged_resource_count > 0) {
    details.push(`${report.unchanged_resource_count} 个无变化`);
  }
  if (report.rejected_credential_count > 0) {
    details.push(`拒绝 ${report.rejected_credential_count} 个凭证`);
    const diagnostics = report.import_diagnostics;
    if (diagnostics != null) {
      const reasons = diagnostics.source_rejections.map(rejection =>
        `${resourceManagerSourceStatusLabel({ status: 5, source_issue: rejection.issue })} ${rejection.count}`,
      );
      if (diagnostics.protected_template_count > 0) {
        reasons.push(`受保护模板 ${diagnostics.protected_template_count}`);
      }
      if (diagnostics.duplicate_credential_count > 0) {
        reasons.push(`同目录重复凭证 ${diagnostics.duplicate_credential_count}`);
      }
      if (reasons.length > 0) details.push(reasons.join("、"));
    }
  }
  if (report.scan_issue_count > 0) {
    details.push(`${report.scan_issue_count} 项扫描问题`);
  }
  return details.join("；");
}

function knownRefreshSummary(report: ResourceManagerScanReport): string {
  const details = [
    `${report.changed_resource_count} 项变化`,
    `${report.unchanged_resource_count} 项无变化`,
  ];
  const missingCount = report.resources.filter(
    resourceManagerCanRemoveMissing,
  ).length;
  const invalidCount = report.resources.filter(
    (resource) =>
      resource.source_issue !== null &&
      resource.source_issue !== "credential_missing" &&
      resource.source_issue !== "container_missing" &&
      resource.source_issue !== "source_unreadable",
  ).length;
  const unreadableCount = report.resources.filter(
    (resource) => resource.source_issue === "source_unreadable",
  ).length;
  if (missingCount > 0) {
    details.push(`${missingCount} 项文件缺失`);
  }
  if (invalidCount > 0) {
    details.push(`${invalidCount} 项凭证异常`);
  }
  if (unreadableCount > 0) {
    details.push(`${unreadableCount} 项无法读取`);
  }
  const classifiedIssueCount = missingCount + invalidCount + unreadableCount;
  if (report.scan_issue_count > classifiedIssueCount) {
    details.push(
      `${report.scan_issue_count - classifiedIssueCount} 项来源状态异常`,
    );
  }
  return details.join("；");
}

function freshnessLabel(value: boolean | null): string {
  if (value === null) return "未索引";
  return value ? "最新" : "待更新";
}

export function indexExecutionFeedbackLabel(value: string | null): string {
  if (value === null) return "";
  const labels: Record<string, string> = {
    "resource.index_waiting_for_channel": "等待可用工作台渠道",
    "resource.index_attempt_running": "后台索引正在运行",
    "resource.index_execution_interrupted": "上次运行中断，等待续作",
    "resource.index_llm_submit_failed": "模型请求暂未送达，等待重试",
    "resource.index_llm_poll_failed": "模型连接暂时中断，等待重连",
    "resource.index_model_still_processing":
      "模型仍在处理，稍后继续读取同一任务",
    "resource.index_external_evidence_still_processing":
      "外部信息任务仍在处理，稍后继续读取同一任务",
    "resource.index_model_invocation_timed_out":
      "模型任务超过总等待上限，本次调用已中止并计入重试",
    "resource.index_external_evidence_invocation_timed_out":
      "外部信息任务超过总等待上限，本次调用已中止并计入重试",
    "resource.index_llm_timeout": "模型响应超时，等待重试",
    "resource.index_llm_execution_failed": "模型执行失败，等待重试",
    "resource.index_llm_cancelled": "模型任务中止，等待重试",
    "resource.index_model_output_budget_exhausted":
      "模型的推理耗尽了输出额度，未生成可索引正文",
    "resource.index_credential_unavailable": "资源凭证暂不可用，等待重试",
    "resource.index_write_failed": "凭证写入暂未完成，等待重试",
    "resource.index_completed": "索引已完整写入",
    "resource.index_completed_with_gaps": "索引已写入，但部分信息待补全",
    "resource.index_source_changed": "资源已变化，本次索引已停止",
    "resource.index_source_entry_limit_exceeded":
      "资源条目超过单次安全扫描上限，尚未调用模型",
    "resource.index_source_depth_limit_exceeded":
      "资源目录层级超过单次安全扫描上限，尚未调用模型",
    "resource.invalid_credential_resolution_conflict":
      "凭证删除或覆写的恢复状态发生冲突，请查看资源凭证并重新处理",
  };
  return labels[value] ?? "后台索引状态已更新";
}

function formatTime(value: number | null): string {
  return value === null ? "" : dateTimeFormatter.format(new Date(value));
}

function formatSize(value: number | null | undefined): string {
  if (value === null || value === undefined) return "";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let amount = value;
  let unit = 0;
  while (amount >= 1_024 && unit < units.length - 1) {
    amount /= 1_024;
    unit += 1;
  }
  return `${unit === 0 ? amount.toFixed(0) : amount.toFixed(1)} ${units[unit]}`;
}
