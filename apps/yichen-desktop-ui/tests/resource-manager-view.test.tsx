import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { renderToStaticMarkup } from "react-dom/server";

import type {
  ResourceControlPlaneDetail,
  ResourceControlPlaneSummary,
  ResourceIndexArtifactDocument,
  ResourceIndexArtifactRef,
  ResourceIndexExecutionBindingLoadResult,
  ResourceIndexPipelineFieldContract,
  ResourceIndexReviewRefillResult,
  ResourceIndexReviewSearchDiagnostics,
  ResourceIndexReviewUnitView,
  ResourceIndexScheme,
  ResourceIndexStageState,
  ResourceManagerResourceInfo,
  ResourceManagerScanReport,
  ResourceTaskProjection,
} from "../../../.tmp/yichen-contracts/index.js";

import { ExternalIndexView } from "../src/components/resources/external-index-view.js";
import type {
  ContentIndexDefinition,
  ContentIndexField,
  ContentIndexView,
} from "../src/components/resources/resource-content-index-model.js";
import {
  ResourceItemIcon,
  resourceItemIconDescriptor,
} from "../src/components/resources/resource-item-icon.js";
import {
  applyResourceIndexCustomFieldFormat,
  createResourceIndexCustomField,
  createResourceManagerTerminalCatalogSyncRetry,
  factDraftValue,
  factReplacementFromDraft,
  formatResourceCustomFieldValue,
  INDEX_CONFIRMATION_WARNING,
  IndexSchemeDialog,
  indexExecutionFeedbackLabel,
  localOverviewPackages,
  normalizeStage1StructureSelection,
  RESOURCE_INDEX_STAGE_NAV_ITEMS,
  RESOURCE_MANAGER_REFRESH_INTERVALS,
  RESOURCE_MANAGER_TERMINAL_CATALOG_SYNC_MAX_ATTEMPTS,
  ResourceClassificationEvidence,
  ResourceCredentialTutorialDialog,
  ResourceCustomFields,
  ResourceExecutionBindingPanel,
  ResourceIndexArtifactBodyDialog,
  ResourceIndexArtifacts,
  ResourceIndexConfirmationDialog,
  ResourceIndexReviewPage,
  ResourceIndexSettingsPage,
  ResourceIndexSettingsWorkspace,
  ResourceIndexStageNavigation,
  ResourceIndexStageUnavailablePanel,
  ResourceItemFactRerunAction,
  ResourceManagerResourceTable,
  type ResourceManagerTerminalCatalogSyncScheduler,
  ResourceManagerView,
  ResourcePipelineFields,
  ResourceRemoveMissingDialog,
  ResourceReviewSearchDiagnostics,
  ResourceStage1DirectSettings,
  ResourceStageFacts,
  ResourceUnifiedIndexFacts,
  resourceAuthorDisplay,
  resourceFactFieldDefinitions,
  resourceIndexArtifactAvailabilityLabel,
  resourceIndexCommandFailureLabel,
  resourceIndexExecutionRoutes,
  resourceIndexReviewDraftFromUnits,
  resourceIndexReviewDraftSaveDecisions,
  resourceIndexReviewFactFieldColumns,
  resourceIndexReviewFailureReadbackPresentation,
  resourceIndexReviewPublishReadbackPresentation,
  resourceIndexReviewReadbackSummary,
  resourceIndexReviewRefillCompletionNotice,
  resourceIndexReviewRefillDisabledReason,
  resourceIndexReviewRefillRequest,
  resourceIndexReviewSavableUnitCount,
  resourceIndexReviewSaveDecisions,
  resourceIndexStatusMarkerCompletion,
  resourceItemFactDisplay,
  resourceItemIndexingNote,
  resourceItemIndexingNoteIsValid,
  resourceItemIndexingNoteUpdateRequest,
  resourceItemSelectionKey,
  resourceItemStageStatuses,
  resourceItemTechnicalSummary,
  resourceManagerAutomaticIndexCandidateCount,
  resourceManagerAutomaticIndexRequest,
  resourceManagerCanEnterClassificationStage,
  resourceManagerCommandFailureLabel,
  resourceManagerCredentialAcquireRequest,
  resourceManagerDirectoryPickerRequest,
  resourceManagerFactPatchRequest,
  resourceManagerIndexStatusLabel,
  resourceManagerImportNotice,
  resourceManagerItemStatus,
  resourceManagerNextItemSelection,
  resourceManagerNextPackageSelection,
  resourceManagerObsoleteFieldCleanupBatches,
  resourceManagerObsoleteFieldCleanupSelections,
  resourceManagerPackageItemsForDisplay,
  resourceManagerRefreshSelections,
  resourceManagerRemoveMissingRequest,
  resourceManagerRequiresFactReview,
  resourceManagerReviewRowRequiresInput,
  resourceManagerReviewRowRequiresInputWithDraft,
  resourceManagerSourceStatusLabel,
  resourceManagerStage1PackageSelections,
  resourceManagerStage1StructureInitialSelection,
  resourceManagerStage1StructureProposalPaths,
  resourceManagerStage1StructureSavedNotice,
  resourceManagerStage1StructureSaveFailureLabel,
  resourceManagerStage2CandidateCount,
  resourceManagerStage2PackageSelections,
  resourceManagerStructureActionUnavailableReason,
  resourceManagerTerminalSyncFailureLabel,
  resourceReviewDraftKey,
  resourceStage1DirectDecisionIsApprovalReady,
  resourceStage1DirectDecisionIsComplete,
  resourceStage1DirectDraftFromRecovery,
  resourceStage1DirectDraftFromReviews,
  resourceStage1DirectDraftRejectsUnit,
  resourceStage1DirectDraftWithUnitRejection,
  resourceStage1DirectPromptUtf8ByteLength,
  resourceStage1DirectRejectUnitLabel,
  resourceStage1DirectSaveDecisions,
  resourceStage1DirectUnitIssueCount,
  resourceStage1NextAdditionKey,
  resourceStage1ReviewCellTone,
  resourceStage1StructureDraftFromReviews,
  resourceStage1StructureDraftSaveDecisions,
  resourceStage1StructureSaveDecisions,
  resourceStage1TaskTimeoutMinutesIsValid,
  resourceStage2ItemBlocksStart,
  resourceStage2ItemHasActiveTask,
  resourceStage2TaskForItem,
  semanticDepthPlaceholder,
  stage1DirectPromptDraftsForCatalog,
  stage1DirectPromptEditDiffers,
  stage1DirectPromptEditIsValid,
  stage1StructureReplacementAcknowledgementIsConsistent,
  stage1StructureSelectionAfterToggle,
  stage1StructureSelectionsEqual,
  stage1StructureWindow,
  validateResourceIndexCustomFields,
} from "../src/components/resources/resource-manager-view.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import { resourceManagerRuntime } from "../src/platform/resource-manager-runtime.js";

class TerminalCatalogSyncScheduler
  implements ResourceManagerTerminalCatalogSyncScheduler
{
  private nextId = 1;
  private readonly timers = new Map<
    number,
    Readonly<{ callback: () => void; delayMs: number }>
  >();

  setTimeout(callback: () => void, delayMs: number): unknown {
    const id = this.nextId;
    this.nextId += 1;
    this.timers.set(id, { callback, delayMs });
    return id;
  }

  clearTimeout(timerId: unknown): void {
    this.timers.delete(timerId as number);
  }

  delays(): number[] {
    return [...this.timers.values()].map((timer) => timer.delayMs);
  }

  runNext(): void {
    const next = [...this.timers.entries()].sort(
      ([left], [right]) => left - right,
    )[0];
    if (next === undefined) return;
    this.timers.delete(next[0]);
    next[1].callback();
  }
}

function settleAsyncWork(): Promise<void> {
  return new Promise((resolve) => setImmediate(resolve));
}

const embeddedArtifactReference: ResourceIndexArtifactRef = {
  artifact_id: "artifact-review-a",
  item_id: null,
  field_id: "package.related_review",
  kind: "related_article",
  origin: "model_generated",
  title: "资料标题",
  lead: "这是只在索引中展示的首句。",
  summary: "轻量摘要",
  source_urls: ["https://example.com/review"],
  sha256: "a".repeat(64),
  body_bytes: 24,
  extension_namespace: "yichen.resource_index_artifact_aaaaaaaaaaaaaaaa",
  extension_ref:
    "extensions/yichen-resource-index-artifact-aaaaaaaaaaaaaaaa.json",
  availability: "embedded",
};

const embeddedArtifactDocument: ResourceIndexArtifactDocument = {
  schema_id: "yichen.resource_index_artifact",
  schema_version: 1,
  reference: embeddedArtifactReference,
  body: "只有明确读取后才应出现的完整正文。",
};

test("resource item icons use the authoritative descriptor and safe fallback set", () => {
  const kinds = ["music", "video", "text", "archive", "unknown"] as const;
  for (const kind of kinds) {
    const html = renderToStaticMarkup(
      <ResourceItemIcon
        descriptor={{
          fallback_kind: kind,
          has_custom_icon: false,
          presentation_revision: 3,
        }}
      />,
    );
    assert.match(html, new RegExp(`resource-item-icon--${kind}`));
    assert.match(html, /<svg/);
    assert.doesNotMatch(html, /file:|data:image/);
  }
  assert.deepEqual(
    resourceItemIconDescriptor({ name: "song.mp3", mime_type: "audio/mpeg" }),
    {
      fallback_kind: "unknown",
      has_custom_icon: false,
      presentation_revision: 0,
    },
  );
});

test("local item icon preview uses opaque identity and presentation revision", async () => {
  const previousWindow = globalThis.window;
  Object.defineProperty(globalThis, "window", {
    value: globalThis,
    configurable: true,
  });
  mockIPC((command, payload) => {
    assert.equal(command, "resource_manager_local_item_icon_preview");
    const envelope = payload as { request: Record<string, unknown> };
    assert.equal(
      envelope.request.command,
      "resource.manager_local_item_icon_preview",
    );
    assert.deepEqual(envelope.request.payload, {
      entry_id: "entry-a",
      item_id: "item-a",
      expected_presentation_revision: 7,
    });
    return {
      protocol_version: envelope.request.protocol_version,
      trace: envelope.request.trace,
      command_id: envelope.request.command_id,
      outcome: {
        status: "succeeded",
        data: {
          media_type: "image/png",
          bytes_base64: "AA==",
          presentation_revision: 7,
        },
      },
    };
  });
  try {
    const result = await resourceManagerRuntime.previewLocalItemIcon({
      entry_id: "entry-a",
      item_id: "item-a",
      expected_presentation_revision: 7,
    });
    assert.equal(result.media_type, "image/png");
    assert.equal(result.presentation_revision, 7);
  } finally {
    clearMocks();
    if (previousWindow === undefined) {
      Reflect.deleteProperty(globalThis, "window");
    } else {
      Object.defineProperty(globalThis, "window", {
        value: previousWindow,
        configurable: true,
      });
    }
  }
});

test("resource manager exposes persistent catalog, indexing, and refresh controls", () => {
  const html = renderToStaticMarkup(
    <ResourceManagerView initialPage="table" onOpenStandardTasks={() => undefined} />,
  );

  assert.match(html, /class="system-surface resource-manager"/);
  assert.match(html, />资源管理器</);
  assert.doesNotMatch(html, />三阶段控制面</);
  assert.doesNotMatch(html, /跨资源任务队列/);
  assert.match(html, /aria-label="索引工作流"/);
  assert.doesNotMatch(html, />第二阶段</);
  assert.match(html, />结构判断</);
  assert.match(html, /resource-manager__workflow-step-number">2<\/span>.*>信息索引<\/button>/u);
  assert.doesNotMatch(html, />开始事实索引</u);
  assert.doesNotMatch(html, />重新索引</);
  assert.match(html, />获取资源凭证</);
  assert.match(html, />引入新资源</);
  assert.match(html, />资源审核表</);
  assert.doesNotMatch(html, />数据库索引</);
  assert.doesNotMatch(html, />重建数据库</);
  assert.match(html, />资源任务</);
  assert.doesNotMatch(html, />任务进度管理面板</);
  assert.doesNotMatch(html, /aria-label="统一索引任务进度"/);
  assert.match(html, />索引设置</);
  assert.match(html, />删除缺失项</);
  assert.doesNotMatch(html, />查看索引方案</);
  assert.doesNotMatch(html, />索引提示词</);
  assert.match(html, />刷新</);
  assert.match(html, />自动刷新</);
  assert.match(
    html,
    /title="查看教程，确认后打开内置空白资源凭证模板所在文件夹"/,
  );
  assert.match(html, /title="选择范围内寻找本项目资源凭证并引入资源目录"/);
  assert.match(
    html,
    /title="按所选间隔刷新已保存资源的位置与凭证状态，不重新扫描引入范围"/,
  );
  assert.match(html, /aria-label="自动刷新间隔"/);
  assert.match(html, />5 分钟</);
  assert.match(html, /<table class="resource-manager__table">/);
  assert.match(html, />资源包</);
  assert.match(html, />总大小</);
  assert.doesNotMatch(html, />子项数</);
  assert.match(html, />资源项</);
  assert.match(html, />逻辑属</);
  assert.match(html, />作者</);
  assert.match(html, />分类</);
  assert.doesNotMatch(html, />数据库切片控制</);
  assert.match(html, />标签</);
  assert.match(html, />索引状态</);
  assert.doesNotMatch(html, />是否已建数据库</);
  assert.match(html, />查看</);
  const orderedHeaders = [
    "资源包",
    "总大小",
    "逻辑属",
    "资源项",
    "作者",
    "标签",
    "分类",
    "索引状态",
    "查看",
  ].map((label) => html.indexOf(`>${label}</th>`));
  assert.ok(orderedHeaders.every((index) => index >= 0));
  assert.deepEqual(
    orderedHeaders,
    [...orderedHeaders].sort((left, right) => left - right),
  );
  assert.match(html, />正在加载资源目录</);
  assert.doesNotMatch(html, />正在读取索引任务</);
  assert.doesNotMatch(html, /resource-manager__supporting-panels/);
  assert.doesNotMatch(
    html,
    />资源包名<\/th>|>绝对路径<\/th>|>是否最新<\/th>|>关键词<\/th>|>资源项分类<\/th>|>资源凭证<\/th>|>边界<\/th>|>文件数<\/th>|>媒体类型<\/th>|>资源 ID<\/th>|>凭证修订<\/th>/,
  );
});

test("resource task navigation exists only with the owner's standard view callback and never creates a parallel floating panel", () => {
  let navigations = 0;
  const local = renderToStaticMarkup(<ResourceManagerView initialPage="table" onOpenStandardTasks={() => { navigations += 1; }} />);
  assert.match(local, />资源任务</);
  assert.doesNotMatch(local, /aria-label="统一索引任务进度"|任务进度管理面板/);
  assert.equal(navigations, 0, "rendering cannot start jobs or navigation");
  const withoutLocalOwnerEntry = renderToStaticMarkup(<ResourceManagerView initialPage="table" />);
  assert.doesNotMatch(withoutLocalOwnerEntry, />资源任务</);
});

test("resource manager defaults to overview and exposes the approved five primary pages", () => {
  const html = renderToStaticMarkup(<ResourceManagerView />);

  for (const label of ["概览", "本地资源", "外部资源", "数据库", "知识库"]) {
    assert.match(html, new RegExp(`>${label}<`));
  }
  assert.match(html, /aria-label="概览页面"/);
  assert.match(html, />资源索引表</);
  assert.match(html, />资源逻辑管理</);
  assert.match(html, />本地资源信息表</);
  assert.match(html, />外部资源索引表</);
  assert.match(html, />运行状态</);
});

test("local overview uses formal information previews and merges item user metadata", () => {
  const resource = {
    entry_id: "entry-overview",
    resource_id: 17,
    credential_revision: 7,
    source_issue: null,
    package_name: "本地包",
    absolute_folder_path: "C:\\resource",
    category: null,
    total_size_bytes: 1024,
    script_facts: {
      boundary_kind: "directory",
      folder_modified_at_unix_ms: 100,
    },
    index_stage: { fact_snapshot: null },
    user_metadata_by_item_id: {
      "item-a": {
        display_name: "人工展示名",
        tags: ["人工标签", "正式标签"],
        icon_source_path: null,
      },
    },
    information_preview_by_item_id: {
      "item-a": {
        resource_definition: "正式 resource_definition 摘要",
        encyclopedia_article: "正式百科预览",
        comment: {
          kind: "comment",
          title: "评论标题",
          author: "评论作者甲",
          url: "https://example.invalid/comment",
          full_text: "评论正文预览",
        },
        text_academic_assessment: {
          kind: "academic_assessment",
          title: "学术评价标题",
          author: "研究者乙",
          url: "https://example.invalid/academic",
          full_text: "学术评价正文预览",
        },
      },
    },
    items: [
      {
        item_id: "item-a",
        containing_group: "正文",
        indexing_note: "",
        boundary_kind: "single_file",
        source_labels: ["source.txt"],
        source_refs: [{ role: "resource_boundary", relative_ref: "磁盘子目录/source.txt" }],
        script_facts: {
          total_size_bytes: 1024,
          modified_at_unix_ms: 100,
          detected_formats: ["text/plain"],
          facets: [],
        },
        llm_semantics: {
          names: {
            origin_regions: [],
            official_original_names: ["正式名称"],
            translated_names: [],
            chinese_names: [],
            english_names: [],
            aliases: [],
            edition_and_version_labels: [],
          },
          name: null,
          aliases: [],
          category: "document",
          tags: ["正式标签"],
          languages: [],
        },
      },
    ],
  } as unknown as ResourceManagerResourceInfo;

  const packages = localOverviewPackages([resource]);
  const firstPackage = packages[0];
  const firstRow = firstPackage?.rows[0];
  assert.ok(firstRow);
  assert.equal(firstRow.name, "人工展示名");
  assert.equal(firstRow.summary, "正式 resource_definition 摘要");
  assert.equal(firstRow.encyclopedia, "正式百科预览");
  assert.equal(
    firstRow.comment,
    "标题：评论标题；评论作者：评论作者甲；正文预览：评论正文预览",
  );
  assert.equal(
    firstRow.academicAssessment,
    "标题：学术评价标题；学术评价作者：研究者乙；正文预览：学术评价正文预览",
  );
  assert.deepEqual(firstRow.tags, ["正式标签", "人工标签"]);
  assert.equal(firstRow.category, "document");
  assert.equal(firstRow.diskFolder, "C:\\resource\\磁盘子目录");

  const field = (id: string, summary: string, format = "text"): ContentIndexField => ({
    id, label: id, template: "*", format, group: "", summary, options: [], meaning: "",
  });
  const definition: ContentIndexDefinition = {
    revision: "fixture",
    templates: [{ id: "text", label: "文本作品", browse: "作品" }],
    fields: [field("template", "template"), field("names", "title"), field("creators", "credits"),
      field("abstract", "intro"), field("tags", "", "tags")],
  };
  const approved: ContentIndexView = {
    published: true,
    credential_revision: 7,
    source_directory: null,
    candidate: {
      execution_ref: "task:unapproved", stale: false,
      values: { abstract: "待审结果不可公开", tags: ["待审标签"] }, references: [],
    },
    values: {
      template: "text", names: [{ name: "已批准题名", relation: "原名" }],
      creators: [{ name: "已批准作者", role: "作者" }],
      abstract: "已批准简介", tags: ["已批准标签", "人工标签"],
      infoSources: [{ kind: "wiki", url: "https://example.invalid/wiki" }],
      notes: { decision: "accept_unknown", note: "待查版本" },
    },
    references: [{ relative_ref: "article.md", kind: "文章" }, { relative_ref: "wiki.md", kind: "wiki" }],
  };
  const projected = localOverviewPackages([resource], {
    logicalFolders: new Map([[17, "一级 / 二级"]]),
    definition, indexedPackages: { "entry-overview": { "item-a": approved } },
  })[0];
  assert.equal(projected?.logicalFolder, "一级 / 二级");
  const publishedRow = projected?.rows[0];
  assert.ok(publishedRow);
  assert.equal(publishedRow.name, "人工展示名");
  assert.equal(publishedRow.catalogTitle, "已批准题名");
  assert.equal(publishedRow.responsible, "作者：已批准作者");
  assert.equal(publishedRow.summary, "已批准简介");
  assert.deepEqual(publishedRow.tags, ["已批准标签", "人工标签", "正式标签"]);
  assert.equal(publishedRow.category, "作品 · 文本作品");
  assert.equal(publishedRow.materials, 1);
  assert.equal(publishedRow.encyclopedia, "1 份快照 · 1 条链接");
  assert.equal(publishedRow.notes, "待核实：待查版本");
  assert.equal(publishedRow.modified, firstRow.modified);
  assert.notEqual(publishedRow.modified, "");
  assert.doesNotMatch(JSON.stringify(publishedRow), /待审结果|待审标签/);

  for (const stale of [{ ...approved, credential_revision: 8 }, { ...approved, published: false }]) {
    const unapprovedRow = localOverviewPackages([resource], {
      definition, indexedPackages: { "entry-overview": { "item-a": stale } },
    })[0]?.rows[0];
    assert.equal(unapprovedRow?.summary, firstRow.summary);
    assert.equal(unapprovedRow?.materials, null);
  }
});

test("resource logic launch stays separate from the index workspace", () => {
  const html = renderToStaticMarkup(
    <ResourceManagerView initialPage="logic" />,
  );

  assert.match(html, />资源逻辑管理</);
  assert.match(html, /aria-label="逻辑文件夹树"/);
  assert.doesNotMatch(html, />开始自动索引|>资源审查|>索引设置/);
});

test("index settings keeps its unsaved settings subtree alive while the nested pipeline page is open", () => {
  const pipelineHtml = renderToStaticMarkup(
    <ResourceIndexSettingsWorkspace
      activePage="pipeline"
      settingsPage={
        <section data-test-page="settings">
          <textarea defaultValue="尚未保存的设置内容" />
        </section>
      }
      pipelinePage={<section data-test-page="pipeline">分类管道</section>}
    />,
  );
  const pipelineSettingsPage = pipelineHtml.match(
    /<div class="resource-manager__settings-workspace-page" data-settings-workspace-page="settings"[^>]*>/,
  )?.[0];
  const activePipelinePage = pipelineHtml.match(
    /<div class="resource-manager__settings-workspace-page" data-settings-workspace-page="pipeline"[^>]*>/,
  )?.[0];

  assert.match(pipelineHtml, /data-active-page="pipeline"/);
  assert.match(pipelineHtml, /尚未保存的设置内容/);
  assert.match(pipelineSettingsPage ?? "", /\shidden=""/);
  assert.doesNotMatch(activePipelinePage ?? "", /\shidden=""/);

  const settingsHtml = renderToStaticMarkup(
    <ResourceIndexSettingsWorkspace
      activePage="settings"
      settingsPage={
        <section data-test-page="settings">
          <textarea defaultValue="尚未保存的设置内容" />
        </section>
      }
      pipelinePage={<section data-test-page="pipeline">分类管道</section>}
    />,
  );
  const activeSettingsPage = settingsHtml.match(
    /<div class="resource-manager__settings-workspace-page" data-settings-workspace-page="settings"[^>]*>/,
  )?.[0];
  const hiddenPipelinePage = settingsHtml.match(
    /<div class="resource-manager__settings-workspace-page" data-settings-workspace-page="pipeline"[^>]*>/,
  )?.[0];

  assert.match(settingsHtml, /data-active-page="settings"/);
  assert.match(settingsHtml, /尚未保存的设置内容/);
  assert.doesNotMatch(activeSettingsPage ?? "", /\shidden=""/);
  assert.match(hiddenPipelinePage ?? "", /\shidden=""/);
});

test("local index settings and review expose the connected Stage 1 and Stage 2 pages", () => {
  assert.deepEqual(
    RESOURCE_INDEX_STAGE_NAV_ITEMS.map((stage) => stage.id),
    ["facts", "information", "knowledge"],
  );
  const settings = renderToStaticMarkup(
    <ResourceIndexStageNavigation
      stage="facts"
      label="索引设置阶段"
      surface="settings"
      onStageChange={() => undefined}
    />,
  );
  const review = renderToStaticMarkup(
    <ResourceIndexStageNavigation
      stage="facts"
      label="资源审查阶段"
      surface="review"
      onStageChange={() => undefined}
    />,
  );
  for (const html of [settings, review]) {
    assert.match(html, /data-stage="facts"/);
    assert.match(html, />第一阶段<\/span><small>事实索引</);
    assert.match(html, /data-stage="information"/);
    assert.match(html, />第二阶段<\/span><small>信息索引</);
    assert.match(html, /data-stage="information" data-stage-state="connected"/);
    assert.doesNotMatch(html, /data-stage="knowledge"/);
    assert.doesNotMatch(html, /data-stage="external"/);
  }
});

test("the production index settings page keeps Stage 1 active while Stage 2 is reachable", () => {
  const html = renderToStaticMarkup(
    <ResourceIndexSettingsPage
      stage="facts"
      busy={null}
      error={null}
      notice={null}
      pipelineCatalogError={null}
      executionBinding={null}
      executionBindingDraft={null}
      executionBindingLoading={false}
      executionBindingError={null}
      indexScheme={null}
      directPromptCatalog={null}
      stage1Workflow={null}
      stage2Settings={null}
      stage2SettingsError={null}
      showIndexScheme={false}
      onStageChange={() => undefined}
      onBack={() => undefined}
      onOpenPipelines={() => undefined}
      onReloadBinding={() => undefined}
      onBindingDraftChange={() => undefined}
      onSaveBinding={() => undefined}
      onSaveStage1DirectPromptEdits={() => undefined}
      onRestoreStage1DirectPrompts={() => undefined}
      onSaveStage1TaskTimeout={() => undefined}
      onOpenIndexScheme={() => undefined}
      onReloadStage2Settings={() => undefined}
      onSaveStage2AdditionalPrompt={async () => undefined}
      onSaveStage2TaskPrompt={async () => undefined}
      onCloseIndexScheme={() => undefined}
      onSaveIndexScheme={() => undefined}
      knowledgeWorkspace={<section>数据库索引设置</section>}
    />,
  );

  assert.match(html, /aria-current="page"[^>]*data-stage="facts"/);
  assert.match(html, /data-stage="information"/);
  assert.doesNotMatch(html, /data-stage="knowledge"/);
  assert.match(html, /第一阶段模型/);
  assert.match(html, /第一阶段索引流程/);
  assert.match(html, /aria-label="第一阶段任务总时限"/);
  assert.match(html, /value="20"/);
  assert.match(html, /统一事实字段尚未载入/);
  assert.match(html, /长链提示词尚未载入/);
  assert.doesNotMatch(html, /data-stage-availability="not-enabled"/);
});

test("reserved local-index pages expose a non-mutating extension contract", () => {
  const settings = renderToStaticMarkup(
    <ResourceIndexStageUnavailablePanel stage="knowledge" surface="settings" />,
  );
  const review = renderToStaticMarkup(
    <ResourceIndexStageUnavailablePanel stage="knowledge" surface="review" />,
  );

  assert.match(settings, /data-stage-availability="not-enabled"/);
  assert.match(
    settings,
    /data-stage-extension-slot="resource-index\.knowledge\.settings\.v1"/,
  );
  assert.match(settings, /准备中 · 未启用/);
  assert.match(settings, /不会创建任务或改写既有索引/);
  assert.match(
    review,
    /data-stage-extension-slot="resource-index\.knowledge\.review\.v1"/,
  );
  assert.match(review, /不会把任何资源标记为已审核/);
});

test("external resources render the aggregate index as a parent page", () => {
  const html = renderToStaticMarkup(
    <ExternalIndexView
      runtime={resourceManagerRuntime}
      initialTarget={{ moduleId: "bilibili", externalResourceId: 42 }}
    />,
  );

  assert.match(html, /data-external-page="index"[^>]*aria-current="page"/);
  assert.match(html, /外部资源索引表/);
  assert.match(html, /外部资源子模块/);
  assert.match(html, /索引设置/);
  assert.doesNotMatch(html, /返回资源管理器/);
  assert.match(html, /aria-label="全部外部资源索引表"/);
  assert.doesNotMatch(html, /aria-label="外部资源子模块"/);
});

test("terminal catalog sync retries independently and stops at its fixed bound", async () => {
  const scheduler = new TerminalCatalogSyncScheduler();
  const retry = createResourceManagerTerminalCatalogSyncRetry(scheduler);
  const failures: number[] = [];
  let calls = 0;
  let exhausted = 0;

  retry.start({
    load: async () => {
      calls += 1;
      throw new Error("transient catalog load failure");
    },
    onFailure: (_error, attempt) => failures.push(attempt),
    onSuccess: () => assert.fail("the failing fixture must not succeed"),
    onExhausted: () => {
      exhausted += 1;
    },
  });
  await settleAsyncWork();
  assert.equal(calls, 1);
  assert.deepEqual(scheduler.delays(), [1_000]);

  scheduler.runNext();
  await settleAsyncWork();
  assert.equal(calls, 2);
  assert.deepEqual(scheduler.delays(), [2_000]);

  scheduler.runNext();
  await settleAsyncWork();
  assert.equal(calls, 3);
  assert.deepEqual(scheduler.delays(), [4_000]);

  scheduler.runNext();
  await settleAsyncWork();
  assert.equal(calls, RESOURCE_MANAGER_TERMINAL_CATALOG_SYNC_MAX_ATTEMPTS);
  assert.deepEqual(failures, [1, 2, 3, 4]);
  assert.equal(exhausted, 1);
  assert.equal(retry.isActive(), false);
  assert.deepEqual(scheduler.delays(), []);

  scheduler.runNext();
  await settleAsyncWork();
  assert.equal(calls, RESOURCE_MANAGER_TERMINAL_CATALOG_SYNC_MAX_ATTEMPTS);
});

test("terminal sync preserves a typed review failure instead of relabeling it as catalog sync", () => {
  const reviewError = new DesktopRuntimeError(
    "resource.manager_storage_integrity_failed",
    "trace-review-terminal",
  );
  assert.equal(
    resourceManagerTerminalSyncFailureLabel(reviewError, reviewError, 4, 4),
    "索引任务已结束，但资源审查队列同步失败；已停止自动重试，请点击刷新（resource.manager_storage_integrity_failed）",
  );
  assert.equal(
    resourceManagerTerminalSyncFailureLabel(new Error("catalog"), null, 1, 4),
    "索引任务已结束，但资源列表同步失败；正在自动重试 1/4（resource.manager_catalog_sync_failed）",
  );
});

test("mixed automatic stages ask the user to split the selection", () => {
  assert.equal(
    resourceIndexCommandFailureLabel(
      new DesktopRuntimeError(
        "resource.manager_mixed_automatic_stages",
        "trace-mixed-stage",
      ),
      "force_update",
    ),
    "所选资源处于不同索引阶段，请分开选择后重试（resource.manager_mixed_automatic_stages）",
  );
});

test("resource catalog failures preserve safe backend diagnostics", () => {
  assert.equal(
    resourceManagerCommandFailureLabel(
      new DesktopRuntimeError(
        "resource.manager_storage_integrity_failed",
        "trace-catalog-compat",
      ),
      "load",
    ),
    "资源目录兼容校验失败（resource.manager_storage_integrity_failed；追踪 trace-catalog-compat）",
  );
  assert.equal(
    resourceManagerCommandFailureLabel(
      new DesktopRuntimeError(
        "resource.manager_review_pending",
        "trace-review-pending",
      ),
      "scan",
    ),
    "上一轮事实索引尚未完成资源审查，请先完成并保存资源审查表（resource.manager_review_pending；追踪 trace-review-pending）",
  );
  assert.equal(
    resourceManagerCommandFailureLabel(
      new Error("C:\\private\\resource-folder"),
      "scan",
    ),
    "资源引入失败",
  );
});

test("artifact catalog renders only lightweight references and gates full text", () => {
  const html = renderToStaticMarkup(
    <ResourceIndexArtifacts
      artifacts={[
        embeddedArtifactReference,
        {
          ...embeddedArtifactReference,
          artifact_id: "artifact-source-only",
          title: "只保留来源",
          sha256: null,
          body_bytes: null,
          extension_namespace: null,
          extension_ref: null,
          availability: "source_only",
        },
        {
          ...embeddedArtifactReference,
          artifact_id: "artifact-capacity",
          title: "容量未嵌入",
          extension_namespace: null,
          extension_ref: null,
          availability: "omitted_capacity",
        },
      ]}
      orphanedArtifacts={[]}
      items={[]}
      loadingArtifactId={null}
      error={null}
      onRead={() => undefined}
    />,
  );

  assert.match(html, />资料标题</);
  assert.match(html, />这是只在索引中展示的首句。</);
  assert.match(html, /href="https:\/\/example.com\/review"/);
  assert.match(html, />凭证内可读</);
  assert.match(html, />仅保留来源</);
  assert.match(html, />容量未嵌入</);
  assert.equal(html.match(/>查看全文</g)?.length, 1);
  assert.doesNotMatch(html, /只有明确读取后才应出现的完整正文/);
  assert.equal(
    resourceIndexArtifactAvailabilityLabel("embedded"),
    "凭证内可读",
  );
});

test("artifact full text hands off to notebook without rendering a second document tree", () => {
  const html = renderToStaticMarkup(
    <ResourceIndexArtifactBodyDialog
      artifact={embeddedArtifactDocument}
      onClose={() => undefined}
    />,
  );

  assert.match(html, /<dialog/);
  assert.match(html, />资料标题</);
  assert.match(html, /role="status"/);
  assert.doesNotMatch(html, /只有明确读取后才应出现的完整正文/);
  assert.doesNotMatch(html, /<pre|<textarea|contenteditable/);
});

test("orphaned item artifacts remain visible and readable", () => {
  const html = renderToStaticMarkup(
    <ResourceIndexArtifacts
      artifacts={[]}
      orphanedArtifacts={[
        {
          reference: embeddedArtifactReference,
          reason: "item_missing",
          orphaned_at_document_revision: 2,
        },
      ]}
      items={[]}
      loadingArtifactId={null}
      error={null}
      onRead={() => undefined}
    />,
  );

  assert.match(html, /资源项已缺失，资料已保留/);
  assert.equal(html.match(/>查看全文</g)?.length, 1);
});

test("artifact runtime command carries workspace and catalog identities, never a path", async () => {
  const previousWindow = globalThis.window;
  Object.defineProperty(globalThis, "window", {
    value: globalThis,
    configurable: true,
  });
  mockIPC((command, payload) => {
    assert.equal(command, "resource_manager_index_artifact_read");
    const request = (payload as { request: Record<string, unknown> }).request;
    assert.equal(request.command, "resource.manager_index_artifact_read");
    assert.deepEqual(request.payload, {
      workspace_id: "workspace-local",
      entry_id: "entry-a",
      artifact_id: "artifact-review-a",
    });
    assert.doesNotMatch(JSON.stringify(request.payload), /credential|path/i);
    return {
      protocol_version: request.protocol_version,
      trace: request.trace,
      command_id: request.command_id,
      outcome: {
        status: "succeeded",
        data: { artifact: embeddedArtifactDocument },
      },
    };
  });
  try {
    const result = await resourceManagerRuntime.readIndexArtifact({
      workspace_id: "workspace-local",
      entry_id: "entry-a",
      artifact_id: "artifact-review-a",
    });
    assert.equal(result.artifact.body, embeddedArtifactDocument.body);
  } finally {
    clearMocks();
    if (previousWindow === undefined) {
      Reflect.deleteProperty(globalThis, "window");
    } else {
      Object.defineProperty(globalThis, "window", {
        value: previousWindow,
        configurable: true,
      });
    }
  }
});

test("unified index runtime command carries only the authorized resource selector", async () => {
  const previousWindow = globalThis.window;
  Object.defineProperty(globalThis, "window", {
    value: globalThis,
    configurable: true,
  });
  mockIPC((command, payload) => {
    assert.equal(command, "resource_manager_index_read");
    const request = (payload as { request: Record<string, unknown> }).request;
    assert.equal(request.command, "resource.manager_index_read");
    assert.deepEqual(request.payload, {
      resource_id: 41,
      item_id: "item-a",
      stage_filter: null,
      view_mode: "current_projection",
    });
    assert.doesNotMatch(
      JSON.stringify(request.payload),
      /owner|pending|credential|path/i,
    );
    return {
      protocol_version: request.protocol_version,
      trace: request.trace,
      command_id: request.command_id,
      outcome: {
        status: "succeeded",
        data: { resource_id: 41, item_id: "item-a", sections: [] },
      },
    };
  });
  try {
    const result = await resourceManagerRuntime.readIndex({
      resource_id: 41,
      item_id: "item-a",
      stage_filter: null,
      view_mode: "current_projection",
    });
    assert.equal(result.resource_id, 41);
  } finally {
    clearMocks();
    if (previousWindow === undefined) {
      Reflect.deleteProperty(globalThis, "window");
    } else {
      Object.defineProperty(globalThis, "window", {
        value: previousWindow,
        configurable: true,
      });
    }
  }
});

test("resource mutation runtime sends intent and visible CAS, then executes by digest only", async () => {
  const previousWindow = globalThis.window;
  Object.defineProperty(globalThis, "window", {
    value: globalThis,
    configurable: true,
  });
  const digest = "a".repeat(64);
  let call = 0;
  mockIPC((command, payload) => {
    call += 1;
    const request = (payload as { request: Record<string, unknown> }).request;
    if (call === 1) {
      assert.equal(command, "resource_manager_mutation_plan");
      assert.equal(request.command, "resource.manager_mutation_plan");
      assert.deepEqual(request.payload, {
        expected_catalog_revision: 4,
        targets: [{ resource_id: 7, expected_resource_revision: 2 }],
        operation: {
          kind: "split",
          outputs: [{ container_name: "volume-two", item_ids: ["chapter-2"] }],
        },
      });
      assert.doesNotMatch(
        JSON.stringify(request.payload),
        /owner|actor|time|source_fence|credential|path|new_resource_id|plan_sha256/i,
      );
      return {
        protocol_version: request.protocol_version,
        trace: request.trace,
        command_id: request.command_id,
        outcome: {
          status: "succeeded",
          data: {
            plan_sha256: digest,
            operation: {
              kind: "split",
              outputs: [
                {
                  new_resource_id: 11,
                  container_name: "volume-two",
                  credential_file_name: "resource-11.ycr",
                  item_ids: ["chapter-2"],
                },
              ],
            },
            impacts: [],
            blockers: [],
            executable: true,
            expires_at_unix_ms: 900_000,
          },
        },
      };
    }
    assert.equal(command, "resource_manager_mutation_execute");
    assert.equal(request.command, "resource.manager_mutation_execute");
    assert.deepEqual(request.payload, { plan_sha256: digest });
    return {
      protocol_version: request.protocol_version,
      trace: request.trace,
      command_id: request.command_id,
      outcome: {
        status: "succeeded",
        data: {
          plan_sha256: digest,
          completed: true,
          applied_step_count: 1,
          stopped_at_sequence: null,
          error_code: null,
        },
      },
    };
  });
  try {
    const preview = await resourceManagerRuntime.planResourceMutation({
      expected_catalog_revision: 4,
      targets: [{ resource_id: 7, expected_resource_revision: 2 }],
      operation: {
        kind: "split",
        outputs: [{ container_name: "volume-two", item_ids: ["chapter-2"] }],
      },
    });
    assert.equal(preview.plan_sha256, digest);
    const result = await resourceManagerRuntime.executeResourceMutation({
      plan_sha256: preview.plan_sha256,
    });
    assert.equal(result.completed, true);
    assert.equal(call, 2);
  } finally {
    clearMocks();
    if (previousWindow === undefined) {
      Reflect.deleteProperty(globalThis, "window");
    } else {
      Object.defineProperty(globalThis, "window", {
        value: previousWindow,
        configurable: true,
      });
    }
  }
});

test("formal resource details render fields from the unified index view", () => {
  const html = renderToStaticMarkup(
    <ResourceUnifiedIndexFacts
      loading={false}
      error={null}
      view={{
        resource_id: 41,
        item_id: "item-a",
        sections: [
          {
            item_id: "item-a",
            stage_id: "resource.index.stage1",
            schema_id: "yichen.resource.stage1_review_projection",
            schema_version: 1,
            publication_revision: 1,
            record_id: "record-a",
            data_revision: 1,
            index_revision: 1,
            schema_manifest_sha256: "a".repeat(64),
            compatibility: "definition_changed",
            source_locators: [],
            fields: [
              {
                stable_field_key: "resource.index.stage1:schema:title",
                frozen_definition: { display_name: "标准名称" },
                current_definition: null,
                values: ["艾尔登法环"],
                provenance: [],
                compatibility: "definition_changed",
                read_only: true,
              },
            ],
            extensions: [],
          },
        ],
      }}
    />,
  );

  assert.match(html, />正式索引</);
  assert.match(html, />字段定义已更新，只读显示</);
  assert.match(html, /<summary>历史字段（1）<\/summary>/);
  assert.match(html, /这些内容不会参与当前索引判断/);
  assert.match(html, />标准名称</);
  assert.match(html, />艾尔登法环</);
});

test("package formal details group direct sections into navigable resource items", () => {
  const itemSection = (
    itemId: string,
    recordId: string,
    canonicalName: string,
  ) => ({
    item_id: itemId,
    stage_id: "resource.index.stage1",
    schema_id: "yichen.resource.stage1_review_projection",
    schema_version: 1,
    publication_revision: 1,
    record_id: recordId,
    data_revision: 1,
    index_revision: 1,
    schema_manifest_sha256: "a".repeat(64),
    compatibility: "current" as const,
    source_locators: [
      {
        relative_ref: `OST/${itemId}.mp3`,
        kind: "file" as const,
        size_bytes: 1024,
        modified_at_unix_ms: 10,
      },
    ],
    fields: [],
    extensions: [
      {
        extension_key: "identity",
        value: { value: { canonical_name: canonicalName } },
        compatibility: "current" as const,
      },
      {
        extension_key: "classification",
        value: { classification_id: "resource.music" },
        compatibility: "current" as const,
      },
      {
        extension_key: "boundary",
        value: { target_kind: "item", relation: "primary" },
        compatibility: "current" as const,
      },
    ],
  });
  const html = renderToStaticMarkup(
    <ResourceUnifiedIndexFacts
      loading={false}
      error={null}
      selectedItemId={null}
      view={{
        resource_id: 41,
        item_id: null,
        sections: [
          {
            item_id: "package-root",
            stage_id: "resource.index.stage1",
            schema_id: "yichen.resource.stage1_review_projection",
            schema_version: 1,
            publication_revision: 1,
            record_id: "record-package",
            data_revision: 1,
            index_revision: 1,
            schema_manifest_sha256: "a".repeat(64),
            compatibility: "current",
            source_locators: [
              {
                relative_ref: ".",
                kind: "directory",
                size_bytes: null,
                modified_at_unix_ms: 10,
              },
            ],
            fields: [
              {
                stable_field_key: "resource.index.stage1:schema:package_name",
                frozen_definition: { display_name: "资源包名称" },
                current_definition: null,
                values: ["Elden Ring OST Package"],
                provenance: [],
                compatibility: "current",
                read_only: true,
              },
            ],
            extensions: [
              {
                extension_key: "boundary",
                value: { target_kind: "package", relation: "standalone" },
                compatibility: "current",
              },
            ],
          },
          itemSection("track-01", "record-01", "Elden Ring"),
          itemSection("track-02", "record-02", "Opening"),
        ],
      }}
      onSelectItem={() => undefined}
    />,
  );

  assert.match(html, />Elden Ring</);
  assert.match(html, />Opening</);
  assert.match(html, />资源包事实</);
  assert.match(html, />Elden Ring OST Package</);
  assert.match(html, />资源项目录</);
  assert.match(html, />resource.music/);
  assert.match(html, /查看 Elden Ring 的正式索引/);
  assert.doesNotMatch(html, /查看 Elden Ring OST Package 的正式索引/);
  assert.match(html, /OST\/track-01.mp3/);
  assert.doesNotMatch(html, />当前结构未提供可直接展示的字段/);
});

test("resource manager discovery recursively scans the selected scope", () => {
  assert.deepEqual(
    resourceManagerDirectoryPickerRequest("scan", "resource-manager-scan-1"),
    {
      request_id: "resource-manager-scan-1",
      mode: "directories",
      multiple: false,
      recursive: true,
      title: "选择资源范围",
      filters: [],
      purpose: "resource.manager_scan",
    },
  );
});

test("automatic refresh offers bounded session-only intervals", () => {
  assert.deepEqual(
    RESOURCE_MANAGER_REFRESH_INTERVALS.map((item) => item.seconds),
    [30, 60, 300, 900, 1_800, 3_600],
  );
});

test("numeric resource states are translated only at the presentation boundary", () => {
  assert.deepEqual(
    [0, 1, 2, 3, 4, 5, 6, 7].map(resourceManagerIndexStatusLabel),
    [
      "未索引",
      "索引中",
      "已索引",
      "待更新",
      "更新中",
      "失败",
      "不可用",
      "等待索引执行器",
    ],
  );
  assert.equal(resourceManagerIndexStatusLabel(255), "未知");
});

test("directory import reports zero truthfully and exposes bounded native rejection reasons", () => {
  const report: ResourceManagerScanReport = {
    scanned_directory_count: 3, credential_candidate_count: 4, rejected_credential_count: 4,
    scan_issue_count: 0, changed_resource_count: 0, unchanged_resource_count: 0, resources: [],
    import_diagnostics: {
      candidate_credential_count: 4, accepted_credential_count: 0,
      source_rejections: [
        { issue: "credential_empty", count: 1 },
        { issue: "credential_checksum_mismatch", count: 1 },
      ],
      protected_template_count: 1, duplicate_credential_count: 1,
    },
  };
  const notice = resourceManagerImportNotice(report);
  assert.match(notice, /^本次未引入资源；/u);
  for (const reason of ["凭证为空 1", "凭证校验失败 1", "受保护模板 1", "同目录重复凭证 1"]) {
    assert.ok(notice.includes(reason), reason);
  }
  assert.doesNotMatch(notice, /已引入资源|\.ycr|C:\\/u);
  const source = readFileSync("apps/yichen-desktop-ui/src/components/resources/resource-manager-view.tsx", "utf8");
  assert.ok(source.includes("setNotice(resourceManagerImportNotice(result.snapshot.report))"));
});

test("legacy scan results do not invent a successful import when diagnostics were not recorded", () => {
  const report: ResourceManagerScanReport = {
    scanned_directory_count: 1, credential_candidate_count: 0, rejected_credential_count: 0,
    scan_issue_count: 1, changed_resource_count: 0, unchanged_resource_count: 0, resources: [],
  };
  assert.match(resourceManagerImportNotice(report), /^目录扫描完成；/u);
  assert.match(resourceManagerImportNotice(report), /1 项扫描问题/u);
  assert.doesNotMatch(resourceManagerImportNotice(report), /已引入资源|本次接受/u);
});

test("source health is presented separately from the numeric index state", () => {
  assert.equal(
    resourceManagerSourceStatusLabel({
      status: 6,
      source_issue: "credential_missing",
    }),
    "文件缺失",
  );
  assert.equal(
    resourceManagerSourceStatusLabel({
      status: 6,
      source_issue: "container_missing",
    }),
    "文件缺失",
  );
  assert.equal(
    resourceManagerSourceStatusLabel({
      status: 6,
      source_issue: "credential_invalid",
    }),
    "凭证损坏",
  );
  assert.equal(
    resourceManagerSourceStatusLabel({
      status: 6,
      source_issue: "credential_checksum_mismatch",
    }),
    "凭证校验失败",
  );
  assert.equal(
    resourceManagerSourceStatusLabel({
      status: 6,
      source_issue: "credential_version_unsupported",
    }),
    "凭证版本较新",
  );
  assert.equal(
    resourceManagerSourceStatusLabel({
      status: 6,
      source_issue: "source_unreadable",
    }),
    "无法读取",
  );
  assert.equal(
    resourceManagerSourceStatusLabel({ status: 2, source_issue: null }),
    "已索引",
  );
  assert.equal(
    resourceManagerSourceStatusLabel({
      status: 0,
      source_issue: null,
      index_execution: {
        last_feedback_code: "resource.index_document_invalid",
      },
    }),
    "索引内容损坏",
  );
  assert.equal(
    resourceManagerSourceStatusLabel({
      status: 2,
      source_issue: null,
      index_execution: {
        last_feedback_code: "resource.index_completed_with_gaps",
      },
    }),
    "已索引（信息待补全）",
  );
  assert.equal(
    indexExecutionFeedbackLabel("resource.index_completed_with_gaps"),
    "索引已写入，但部分信息待补全",
  );
  assert.equal(
    indexExecutionFeedbackLabel(
      "resource.invalid_credential_resolution_conflict",
    ),
    "凭证删除或覆写的恢复状态发生冲突，请查看资源凭证并重新处理",
  );
});

test("automatic index selects only explicitly stale indexed resources", () => {
  const resources = [
    { status: 2, is_latest: true },
    { status: 2, is_latest: false },
    { status: 2, is_latest: null },
    { status: 7, is_latest: null },
  ] as const;

  assert.equal(resourceManagerAutomaticIndexCandidateCount(resources), 1);
});

function completedFactStage(): ResourceIndexStageState {
  const modelProvenance = {
    kind: "model_generated" as const,
    producer_id: "resource.fact.test",
    run_id: "run-facts",
    model_ref: "test/model",
    source_urls: [],
    recorded_at_unix_ms: 10,
  };
  return {
    execution_mode: "automatic",
    boundary_review: [],
    review_units: [],
    fact_snapshot: {
      schema_id: "yichen.resource_index.fact_snapshot",
      schema_version: 1,
      revision: 3,
      generation: 2,
      credential_revision: 1,
      source_fingerprint_sha256: "a".repeat(64),
      item_ids: ["item-a"],
      required_facts: [{ item_id: "item-a", field_id: "item.title" }],
      script_values: [],
      generated_values: [
        {
          item_id: "item-a",
          value: {
            field_id: "item.title",
            status: "known",
            values: ["Title"],
            evidence_urls: [],
          },
          provenance: modelProvenance,
        },
      ],
      human_overrides: [],
      classifications: [
        {
          item_id: "item-a",
          generated: {
            status: "known",
            classification_id: "resource.document",
            confidence_basis_points: 9_000,
            rationale: "Document evidence",
            provenance: modelProvenance,
          },
          human_override: null,
        },
      ],
      captured_at_unix_ms: 10,
    },
    receipts: {
      facts: {
        receipt_id: "receipt-facts",
        run_id: "run-facts",
        status: "completed",
        fact_snapshot_revision: 3,
        fact_snapshot_sha256: "b".repeat(64),
        completed_at_unix_ms: 11,
      },
      classifications: [],
      knowledge: [],
    },
  };
}

test("direct Stage 1 rows use approved fields without a legacy fact snapshot", () => {
  const resource = {
    entry_id: "entry-direct",
    package_name: "小说",
    status: 2,
    source_issue: null,
    update_detected: false,
    index_execution: { last_feedback_code: "resource.stage1.direct_published" },
    index_stage: {
      execution_mode: "automatic",
      boundary_review: [],
      review_units: [],
      fact_snapshot: null,
      receipts: { facts: null, classifications: [], knowledge: [] },
    },
    stage2_admissions: [
      {
        item_id: "item-approved",
        status: "eligible",
        reason_code: "resource.stage2.admission.eligible",
      },
      {
        item_id: "item-placeholder",
        status: "facts_not_published",
        reason_code: "resource.stage2.admission.facts_not_published",
      },
    ],
    items: [
      {
        item_id: "item-approved",
        llm_semantics: {
          pipeline_fields: {
            "stage1_direct.identity": "record-approved",
            "stage1_direct.classification": "resource.document",
            "identity.original_title": {
              field_id: "identity.original_title",
              status: "value",
              value: "陰陽師",
            },
            "identity.translated_titles": {
              field_id: "identity.translated_titles",
              status: "value",
              value: [
                {
                  name: "阴阳师",
                  language: "zh-CN",
                  translation_kind: "官方正式译名",
                },
              ],
            },
          },
        },
      },
      {
        item_id: "item-placeholder",
        llm_semantics: { pipeline_fields: {} },
      },
    ],
  } as unknown as ResourceManagerResourceInfo;

  assert.deepEqual(resourceManagerItemStatus(resource), {
    label: "部分资源项已完成",
    tone: "pending",
  });
  assert.deepEqual(resourceManagerItemStatus(resource, "item-approved"), {
    label: "事实索引完成",
    tone: "normal",
  });
  assert.deepEqual(resourceManagerItemStatus(resource, "item-placeholder"), {
    label: "未索引",
    tone: "pending",
  });
  assert.equal(
    resourceIndexStatusMarkerCompletion(resource, "item-approved", "facts")
      .complete,
    true,
  );
  assert.equal(
    resourceIndexStatusMarkerCompletion(resource, "item-placeholder", "facts")
      .complete,
    false,
  );
  assert.equal(
    resourceIndexStatusMarkerCompletion(resource, null, "facts").complete,
    false,
  );
  assert.equal(
    resourceItemFactDisplay(
      resource,
      "item-approved",
      "identity.original_title",
    ),
    "陰陽師",
  );
  assert.equal(
    resourceItemFactDisplay(
      resource,
      "item-approved",
      "identity.translated_titles",
    ),
    "阴阳师（zh-CN · 官方正式译名）",
  );
  const newlyStructured = {
    ...resource,
    stage2_admissions: [
      {
        item_id: "item-new",
        status: "facts_not_published",
        reason_code: "resource.stage2.admission.facts_not_published",
      },
    ],
    items: [
      {
        item_id: "item-new",
        llm_semantics: { pipeline_fields: {} },
      },
    ],
  } as unknown as ResourceManagerResourceInfo;
  assert.deepEqual(resourceManagerItemStatus(newlyStructured), {
    label: "未索引",
    tone: "pending",
  });
  assert.deepEqual(resourceManagerItemStatus(newlyStructured, "item-new"), {
    label: "未索引",
    tone: "pending",
  });
  const legacyUpdated = {
    ...resource,
    update_detected: false,
    stage2_admissions: [
      {
        item_id: "legacy-item",
        status: "historical_terminal",
        reason_code: "resource.stage2.admission.historical_terminal",
      },
    ],
    index_stage: {
      ...resource.index_stage,
      fact_snapshot: { item_ids: ["legacy-item"] },
    },
    items: [
      {
        item_id: "legacy-item",
        llm_semantics: { pipeline_fields: {} },
      },
    ],
  } as unknown as ResourceManagerResourceInfo;
  assert.deepEqual(resourceManagerItemStatus(legacyUpdated, "legacy-item"), {
    label: "历史事实可读，不能进入信息索引",
    tone: "pending",
  });
});

test("failed catalog resources always use the shared red row tone", () => {
  const resource = {
    status: 5,
    source_issue: null,
    update_detected: false,
    information_indexed: true,
    index_execution: { last_feedback_code: null },
    index_stage: {
      fact_snapshot: null,
      receipts: { facts: null },
    },
    stage2_admissions: [],
    items: [],
  } as unknown as ResourceManagerResourceInfo;

  assert.deepEqual(resourceManagerItemStatus(resource), {
    label: "资源项存在错误",
    tone: "danger",
  });
});

test("invalid fact publication keeps the package red even beside eligible or historical items", () => {
  const base = {
    status: 2,
    source_issue: null,
    update_detected: false,
    information_indexed: false,
    index_execution: { last_feedback_code: null },
    index_stage: {
      fact_snapshot: null,
      receipts: { facts: null },
    },
    items: [{ item_id: "item-a" }, { item_id: "item-b" }],
  };
  for (const companionStatus of ["eligible", "historical_terminal"] as const) {
    const resource = {
      ...base,
      stage2_admissions: [
        { item_id: "item-a", status: companionStatus },
        { item_id: "item-b", status: "publication_invalid" },
      ],
    } as unknown as ResourceManagerResourceInfo;
    assert.deepEqual(resourceManagerItemStatus(resource), {
      label: "事实发布记录无效",
      tone: "danger",
    });
  }
});

test("structure actions remain available for a fully structured catalog", () => {
  assert.equal(
    resourceManagerStructureActionUnavailableReason({
      busy: false,
      catalogLoaded: true,
      credentialReadPending: false,
      indexSchemeLoaded: true,
    }),
    null,
  );
  assert.equal(
    resourceManagerStructureActionUnavailableReason({
      busy: false,
      catalogLoaded: true,
      credentialReadPending: true,
      indexSchemeLoaded: true,
    }),
    "正在读取资源凭证，完整目录就绪后才能执行结构判断",
  );
});

test("manual refresh uses selected packages and an empty list for global scope", () => {
  const resources = [
    { entry_id: "entry-b", record_revision: 4 },
    { entry_id: "entry-a", record_revision: 2 },
  ] as const;
  assert.deepEqual(resourceManagerRefreshSelections(resources, new Set()), []);
  assert.deepEqual(
    resourceManagerRefreshSelections(resources, new Set(["entry-a"])),
    [{ entry_id: "entry-a", expected_revision: 2 }],
  );
});

test("obsolete field cleanup keeps item selections narrower than package selections", () => {
  const resources = [
    {
      entry_id: "entry-a",
      record_revision: 2,
      credential_revision: 5,
      items: [{ item_id: "item-a" }, { item_id: "item-b" }],
    },
    {
      entry_id: "entry-b",
      record_revision: 3,
      credential_revision: 6,
      items: [{ item_id: "item-c" }],
    },
  ] as unknown as ResourceManagerResourceInfo[];
  assert.deepEqual(
    resourceManagerObsoleteFieldCleanupSelections(
      resources,
      new Set(),
      new Set(),
      new Set(),
    ),
    [
      {
        entry_id: "entry-a",
        expected_record_revision: 2,
        expected_credential_revision: 5,
        item_ids: null,
      },
      {
        entry_id: "entry-b",
        expected_record_revision: 3,
        expected_credential_revision: 6,
        item_ids: null,
      },
    ],
  );
  assert.deepEqual(
    resourceManagerObsoleteFieldCleanupSelections(
      resources,
      new Set(["entry-a"]),
      new Set([resourceItemSelectionKey("entry-a", "item-b")]),
      new Set(),
    ),
    [
      {
        entry_id: "entry-a",
        expected_record_revision: 2,
        expected_credential_revision: 5,
        item_ids: ["item-b"],
      },
    ],
  );
});

test("obsolete field cleanup splits explicit selections at the backend limit", () => {
  const selections = Array.from({ length: 513 }, (_, index) => ({
    entry_id: `entry-${index}`,
    expected_record_revision: 1,
    expected_credential_revision: 1,
    item_ids: null,
  }));
  const batches = resourceManagerObsoleteFieldCleanupBatches(selections);
  assert.deepEqual(
    batches.map((batch) => batch.length),
    [512, 1],
  );
});

test("information and database markers consume credential-derived item projections", () => {
  const resource = {
    source_issue: null,
    status: 2,
    update_detected: false,
    information_indexed: false,
    knowledge_indexed: false,
    index_stage: {
      boundary_review: [],
      // These stale receipts must not override the current credential fields.
      receipts: {
        facts: { status: "completed" },
        classifications: [{ status: "completed" }],
        knowledge: [{ status: "completed" }],
      },
    },
    stage2_admissions: [
      {
        item_id: "item-complete",
        status: "eligible",
        reason_code: "resource.stage2.admission.eligible",
      },
      {
        item_id: "item-pending",
        status: "facts_not_published",
        reason_code: "resource.stage2.admission.facts_not_published",
      },
    ],
    items: [
      {
        item_id: "item-complete",
        information_indexed: true,
        knowledge_indexed: true,
      },
      {
        item_id: "item-pending",
        information_indexed: false,
        knowledge_indexed: false,
      },
    ],
  } as unknown as ResourceManagerResourceInfo;

  assert.equal(
    resourceIndexStatusMarkerCompletion(resource, "item-complete", "facts")
      .complete,
    true,
  );
  assert.equal(
    resourceIndexStatusMarkerCompletion(resource, "item-pending", "facts")
      .complete,
    false,
  );
  assert.equal(
    resourceIndexStatusMarkerCompletion(resource, null, "facts").complete,
    false,
  );
  assert.equal(
    resourceIndexStatusMarkerCompletion(
      resource,
      "item-complete",
      "information",
    ).complete,
    true,
  );
  assert.deepEqual(resourceManagerItemStatus(resource, "item-complete"), {
    label: "信息索引完成",
    tone: "normal",
  });
  assert.equal(
    resourceIndexStatusMarkerCompletion(resource, "item-complete", "knowledge")
      .complete,
    true,
  );
  assert.equal(
    resourceIndexStatusMarkerCompletion(resource, null, "information").complete,
    false,
  );
  assert.equal(
    resourceIndexStatusMarkerCompletion(resource, null, "knowledge").complete,
    false,
  );
  assert.equal(
    resourceIndexStatusMarkerCompletion(resource, "missing-item", "knowledge")
      .complete,
    false,
  );

  const completeResource = {
    ...resource,
    information_indexed: true,
    knowledge_indexed: true,
    stage2_admissions: resource.stage2_admissions.map((admission) => ({
      ...admission,
      status: "eligible",
      reason_code: "resource.stage2.admission.eligible",
    })),
    items: resource.items.map((item) => ({
      ...item,
      information_indexed: true,
      knowledge_indexed: true,
    })),
  } as unknown as ResourceManagerResourceInfo;
  for (const key of [
    "structure",
    "facts",
    "information",
    "knowledge",
  ] as const) {
    assert.equal(
      resourceIndexStatusMarkerCompletion(completeResource, null, key).complete,
      true,
      `package marker ${key} should use the complete current projection`,
    );
  }
});

test("resource table renders package boundary separators for row-spanned groups", () => {
  const stage = completedFactStage();
  const resource = {
    entry_id: "entry-boundary-a",
    package_name: "多资源项资源包",
    status: 2,
    source_issue: null,
    index_stage: stage,
    items: [
      {
        item_id: "item-a",
        source_refs: [],
        llm_semantics: { tags: [], creators: [] },
      },
      {
        item_id: "item-b",
        source_refs: [],
        llm_semantics: { tags: [], creators: [] },
      },
    ],
  } as unknown as ResourceManagerResourceInfo;
  const html = renderToStaticMarkup(
    <ResourceManagerResourceTable
      resources={[resource]}
      loading={false}
      classificationOptionLabels={new Map()}
      onSelectionChange={() => undefined}
      onView={() => undefined}
    />,
  );
  assert.equal(html.match(/resource-manager__package-row--first/g)?.length, 1);
  assert.equal(html.match(/resource-manager__package-row--last/g)?.length, 1);
  assert.match(
    html,
    /<tr[^>]*resource-manager__package-row--first[^>]*>[\s\S]*(?:rowSpan|rowspan)="2"/u,
  );
  assert.match(
    html,
    /<tr[^>]*resource-manager__package-row--last[^>]*>[\s\S]*item-b/u,
  );
  const resourceManagerStylesheet = readFileSync(
    "apps/yichen-desktop-ui/src/components/resources/resource-manager-view.css",
    "utf8",
  );
  assert.match(
    resourceManagerStylesheet,
    /\.resource-manager__package-rowgroup\s*>\s*tr\.resource-manager__package-row--first\s*>\s*\*\s*\{[\s\S]*?border-top:\s*2px/u,
  );
  assert.match(
    resourceManagerStylesheet,
    /\.resource-manager__package-rowgroup\s*>\s*tr\.resource-manager__package-row--last\s*>\s*\*\s*\{[\s\S]*?border-bottom:\s*2px/u,
  );
  assert.match(
    resourceManagerStylesheet,
    /\.resource-manager__package-row--first\s*>\s*\.resource-manager__merged-cell\s*\{[\s\S]*?border-bottom:\s*2px/u,
  );
});

test("resource table renders one continuous item row per package child", () => {
  const stage = completedFactStage();
  const resource = {
    entry_id: "entry-a",
    package_name: "黑暗之魂",
    status: 2,
    source_issue: null,
    index_stage: stage,
    llm_semantics: {
      creators: ["出版社"],
      tags: [],
    },
    items: [
      {
        item_id: "item-a",
        source_labels: ["DARK SOULS.zip"],
        boundary_kind: "single_file",
        containing_group: "游戏本体",
        source_refs: [
          { relative_ref: "游戏本体/DARK SOULS.zip", role: "primary" },
        ],
        script_facts: {
          total_size_bytes: 1_024,
          modified_at_unix_ms: 20,
          inspected_at_unix_ms: 20,
          detected_formats: ["zip"],
          facets: [
            {
              kind: "image",
              width_px: 3_840,
              height_px: 2_160,
            },
          ],
          completeness: "complete",
        },
        llm_semantics: {
          names: {
            origin_regions: ["日本"],
            official_original_names: ["DARK SOULS"],
            chinese_names: ["黑暗之魂"],
            english_names: ["DARK SOULS"],
            aliases: [],
            edition_and_version_labels: [],
          },
          name: null,
          aliases: [],
          creators: ["作者"],
          tags: [],
        },
      },
      {
        item_id: "item-b",
        source_labels: ["DARK SOULS II.zip"],
        boundary_kind: "single_file",
        containing_group: "游戏本体",
        source_refs: [
          { relative_ref: "游戏本体/DARK SOULS II.zip", role: "primary" },
        ],
        script_facts: {
          total_size_bytes: 2_048,
          modified_at_unix_ms: 30,
          inspected_at_unix_ms: 30,
          detected_formats: ["zip"],
          facets: [],
          completeness: "complete",
        },
        llm_semantics: {
          names: {
            origin_regions: ["日本"],
            official_original_names: ["DARK SOULS II"],
            chinese_names: ["黑暗之魂 II"],
            english_names: ["DARK SOULS II"],
            aliases: [],
            edition_and_version_labels: [],
          },
          name: null,
          aliases: [],
          creators: ["旧作者"],
          tags: [],
          pipeline_fields: {
            "identity.responsible_entities": {
              field_id: "identity.responsible_entities",
              status: "value",
              value: ["作者二", "发行商"],
            },
          },
        },
      },
    ],
  } as unknown as ResourceManagerResourceInfo;
  const html = renderToStaticMarkup(
    <ResourceManagerResourceTable
      resources={[resource]}
      loading={false}
      selectedEntryIds={new Set(["entry-a"])}
      selectedItemKeys={
        new Set([resourceItemSelectionKey("entry-a", "item-b")])
      }
      wholePackageEntryIds={new Set()}
      controlPlaneSummaries={new Map()}
      controlPlaneDetails={new Map()}
      classificationOptionLabels={new Map([["resource.document", "文档资源"]])}
      onAllSelectionChange={() => undefined}
      onSelectionChange={() => undefined}
      onView={() => undefined}
    />,
  );

  assert.equal(html.match(/resource-manager__identity-cell/g)?.length, 2);
  assert.match(html, /rowSpan="2"|rowspan="2"/);
  assert.match(html, /1 \/ 1 个资源包 · 2 \/ 2 个资源项/);
  assert.equal(html.match(/data-resource-level="package"/g)?.length ?? 0, 0);
  assert.equal(html.match(/data-resource-level="item"/g)?.length, 2);
  assert.equal(html.match(/data-parent-entry-id="entry-a"/g)?.length, 2);
  assert.match(html, /scope="rowgroup"/);
  assert.equal(html.match(/resource-manager__item-heading/g)?.length, 2);
  assert.equal(html.match(/resource-item-icon--unknown/g)?.length, 2);
  assert.match(html, />游戏本体</);
  assert.match(html, />黑暗之魂</);
  assert.match(html, />索引状态</);
  assert.match(html, /出版社 作者/);
  assert.match(html, /出版社 作者二 发行商/);
  assert.match(html, /title="已完成结构判断"/);
  assert.match(html, /class="resource-manager__index-status-marker[^>]*>√</);
  assert.doesNotMatch(
    html,
    /未完成数据库索引|>信息索引<|>知识索引<|第三阶段 TEST|等待控制面/,
  );
  assert.match(html, /aria-label="调整 黑暗之魂 的资源结构"/);
  assert.match(html, /aria-label="选择全部可见资源项"/);
  assert.match(
    html,
    /<input type="checkbox" aria-label="选择资源项 黑暗之魂 II" checked=""/,
  );
  const partialPackageCheckbox = html.match(
    /<input type="checkbox"[^>]*aria-label="选择资源包 黑暗之魂"[^>]*>/,
  )?.[0];
  assert.ok(partialPackageCheckbox);
  assert.match(partialPackageCheckbox, /aria-checked="mixed"/);
  assert.doesNotMatch(partialPackageCheckbox, /checked=""/);
  assert.doesNotMatch(html, /3840|2160|绝对路径|关键词/);
  assert.equal(resourceAuthorDisplay(resource, "item-a"), "出版社 作者");
  assert.equal(
    resourceAuthorDisplay(resource, "item-b"),
    "出版社 作者二 发行商",
  );
  assert.doesNotMatch(html, /旧作者/);

  assert.deepEqual(
    resourceManagerPackageItemsForDisplay(resource).map((item) => item.item_id),
    ["item-a", "item-b"],
  );

  const firstResourceItem = resource.items[0];
  assert.ok(firstResourceItem);
  const duplicateItemResource = {
    ...resource,
    entry_id: "entry-b",
    package_name: "只狼资料包",
    items: [
      {
        ...structuredClone(firstResourceItem),
        item_id: "item-a",
        source_labels: ["SEKIRO.zip"],
        source_refs: [{ relative_ref: "游戏本体/SEKIRO.zip", role: "primary" }],
        containing_group: "游戏本体",
        llm_semantics: {
          ...structuredClone(firstResourceItem.llm_semantics),
          names: {
            origin_regions: ["日本"],
            official_original_names: ["SEKIRO"],
            chinese_names: ["只狼"],
            english_names: ["SEKIRO"],
            aliases: [],
            edition_and_version_labels: [],
          },
        },
      },
    ],
  } as unknown as ResourceManagerResourceInfo;
  const packageOnlyResource = {
    ...resource,
    entry_id: "entry-empty",
    package_name: "待整理空包",
    items: [],
  } as unknown as ResourceManagerResourceInfo;
  const groupedHtml = renderToStaticMarkup(
    <ResourceManagerResourceTable
      resources={[resource, duplicateItemResource, packageOnlyResource]}
      loading={false}
      selectedEntryIds={new Set()}
      controlPlaneSummaries={new Map()}
      controlPlaneDetails={new Map()}
      classificationOptionLabels={new Map()}
      onAllSelectionChange={() => undefined}
      onSelectionChange={() => undefined}
      onView={() => undefined}
    />,
  );
  assert.match(groupedHtml, /3 \/ 3 个资源包 · 3 \/ 3 个资源项/);
  assert.match(groupedHtml, /aria-label="搜索本地资源"/);
  assert.equal(
    groupedHtml.match(/resource-manager__package-rowgroup/g)?.length,
    3,
  );
  assert.equal(
    groupedHtml.match(/resource-manager__package-row--first/g)?.length,
    3,
  );
  assert.equal(
    groupedHtml.match(/resource-manager__package-row--last/g)?.length,
    3,
  );
  assert.equal(groupedHtml.match(/data-parent-entry-id="entry-a"/g)?.length, 2);
  assert.equal(groupedHtml.match(/data-parent-entry-id="entry-b"/g)?.length, 1);
  assert.match(groupedHtml, /尚未确定资源项/);

  const packageGroup = (entryId: string) => {
    const start = groupedHtml.indexOf(`data-resource-entry-id="${entryId}"`);
    assert.notEqual(start, -1);
    const end = groupedHtml.indexOf("</tbody>", start);
    assert.notEqual(end, -1);
    return groupedHtml.slice(start, end);
  };
  const firstPackageGroup = packageGroup("entry-a");
  const duplicateIdPackageGroup = packageGroup("entry-b");
  const emptyPackageGroup = packageGroup("entry-empty");
  assert.match(firstPackageGroup, /黑暗之魂/);
  assert.doesNotMatch(firstPackageGroup, /只狼资料包|SEKIRO\.zip/);
  assert.equal(
    firstPackageGroup.match(/resource-manager__package-row--first/g)?.length,
    1,
  );
  assert.equal(
    firstPackageGroup.match(/resource-manager__package-row--last/g)?.length,
    1,
  );
  assert.equal(
    firstPackageGroup.match(/aria-label="选择资源包 黑暗之魂"/g)?.length,
    1,
  );
  assert.match(
    firstPackageGroup,
    /resource-manager__select-column resource-manager__merged-cell" row(?:S|s)pan="2"/,
  );
  assert.equal(firstPackageGroup.match(/aria-label="选择资源项 /g)?.length, 2);
  assert.match(duplicateIdPackageGroup, /只狼资料包/);
  assert.doesNotMatch(duplicateIdPackageGroup, /黑暗之魂|DARK SOULS\.zip/);
  assert.equal(
    duplicateIdPackageGroup.match(/aria-label="选择资源包 只狼资料包"/g)
      ?.length,
    1,
  );
  assert.match(emptyPackageGroup, /aria-label="选择资源包 待整理空包"/);
  assert.equal(
    emptyPackageGroup.match(/resource-manager__package-only-cell/g)?.length,
    3,
  );
  const resourceManagerStylesheet = readFileSync(
    "apps/yichen-desktop-ui/src/components/resources/resource-manager-view.css",
    "utf8",
  );
  assert.match(
    resourceManagerStylesheet,
    /\.resource-manager__package-only-cell\s*\{[\s\S]*?border-right:\s*1px solid var\(--color-border-subtle\);/u,
  );

  const selectedEmptyPackageHtml = renderToStaticMarkup(
    <ResourceManagerResourceTable
      resources={[packageOnlyResource]}
      loading={false}
      selectedEntryIds={new Set(["entry-empty"])}
      classificationOptionLabels={new Map()}
      onSelectionChange={() => undefined}
      onView={() => undefined}
    />,
  );
  assert.match(
    selectedEmptyPackageHtml,
    /<input type="checkbox" aria-label="选择资源包 待整理空包" checked=""/,
  );
  assert.match(selectedEmptyPackageHtml, /aria-label="选择全部可见资源包"/);
  assert.match(selectedEmptyPackageHtml, /尚无可选资源项/);
});

test("Stage 1 structure selection keeps only one side of a parent-child choice", () => {
  const childSelected = stage1StructureSelectionAfterToggle(
    new Set(["官方漫画/吹雪加油"]),
    "官方漫画",
    true,
  );
  assert.deepEqual([...childSelected], ["官方漫画"]);

  const parentSelected = stage1StructureSelectionAfterToggle(
    new Set(["官方漫画"]),
    "官方漫画/吹雪加油/1.pdf",
    true,
  );
  assert.deepEqual([...parentSelected], ["官方漫画/吹雪加油/1.pdf"]);

  const cleared = stage1StructureSelectionAfterToggle(
    parentSelected,
    "官方漫画/吹雪加油/1.pdf",
    false,
  );
  assert.equal(cleared.size, 0);

  const rootIgnored = stage1StructureSelectionAfterToggle(
    new Set([".", "官方漫画", "官方漫画/吹雪加油/1.pdf"]),
    ".",
    true,
  );
  assert.deepEqual([...rootIgnored], ["官方漫画"]);
  assert.deepEqual(
    normalizeStage1StructureSelection([
      ".",
      "官方漫画/吹雪加油/1.pdf",
      "官方漫画",
      "设定集\\人物.pdf",
    ]),
    ["官方漫画", "设定集/人物.pdf"],
  );
});

test("Stage 1 structure persistence readback compares normalized complete sets", () => {
  assert.equal(
    stage1StructureSelectionsEqual(
      ["官方漫画\\吹雪加油", "/设定集/"],
      ["设定集", "官方漫画/吹雪加油"],
    ),
    true,
  );
  assert.equal(
    stage1StructureSelectionsEqual(
      ["官方漫画/吹雪加油", "设定集"],
      ["官方漫画/吹雪加油"],
    ),
    false,
  );
});

test("Stage 1 structure replacement trusts only a catalog-bound authoritative acknowledgement", () => {
  const acknowledgement = {
    entry_id: "entry-a",
    selected_paths: ["官方漫画", "设定集/人物.pdf"],
    resource_item_count: 2,
    added_item_ids: [],
    removed_item_ids: [],
    catalog: {
      resources: [
        {
          entry_id: "entry-a",
          item_count: 2,
          items: [
            {
              source_refs: [
                { role: "resource_boundary", relative_ref: "官方漫画" },
              ],
            },
            {
              source_refs: [
                { role: "resource_boundary", relative_ref: "设定集/人物.pdf" },
              ],
            },
          ],
        },
      ],
    },
  } as unknown as Parameters<
    typeof stage1StructureReplacementAcknowledgementIsConsistent
  >[0];

  assert.equal(
    stage1StructureReplacementAcknowledgementIsConsistent(
      acknowledgement,
      acknowledgement.selected_paths,
    ),
    true,
  );
  assert.equal(
    stage1StructureReplacementAcknowledgementIsConsistent(
      { ...acknowledgement, selected_paths: [".", "官方漫画"] },
      ["官方漫画"],
    ),
    false,
  );
  assert.equal(
    stage1StructureReplacementAcknowledgementIsConsistent(
      {
        ...acknowledgement,
        catalog: { ...acknowledgement.catalog, resources: [] },
      },
      acknowledgement.selected_paths,
    ),
    false,
  );

  const emptyAcknowledgement = {
    ...acknowledgement,
    selected_paths: [],
    resource_item_count: 0,
    removed_item_ids: ["item-a", "item-b"],
    catalog: {
      ...acknowledgement.catalog,
      resources: [
        {
          entry_id: "entry-a",
          item_count: 0,
          items: [],
        },
      ],
    },
  } as unknown as Parameters<
    typeof stage1StructureReplacementAcknowledgementIsConsistent
  >[0];
  assert.equal(
    stage1StructureReplacementAcknowledgementIsConsistent(
      emptyAcknowledgement,
      [],
    ),
    true,
  );
});

test("Stage 1 structure proposals prefill only a compatible empty formal selection", () => {
  const nodes = [
    {
      relative_path: "books",
      selectable: true,
    },
    {
      relative_path: "books/chapter.epub",
      selectable: true,
    },
    {
      relative_path: "manual.pdf",
      selectable: true,
    },
    {
      relative_path: "missing",
      selectable: false,
    },
  ];

  assert.deepEqual(
    resourceManagerStage1StructureInitialSelection(
      [],
      ["books/chapter.epub", "missing", "books"],
      nodes,
    ),
    ["books"],
  );
  assert.deepEqual(
    resourceManagerStage1StructureInitialSelection(
      ["manual.pdf"],
      ["books"],
      nodes,
    ),
    ["manual.pdf"],
  );

  const reviews = [
    {
      review_binding: { entry_id: "entry-a" },
      proposed_boundary_paths: ["books"],
    },
  ];
  assert.deepEqual(
    resourceManagerStage1StructureProposalPaths(reviews as never, "entry-a"),
    ["books"],
  );
  assert.deepEqual(
    resourceManagerStage1StructureProposalPaths(reviews as never, "entry-b"),
    [],
  );
});

test("Stage 1 structure save failures never claim a durable save", () => {
  const failure = new DesktopRuntimeError(
    "resource.stage1.start_failed",
    "trace-stage1",
  );
  const saveFailure = resourceManagerStage1StructureSaveFailureLabel(failure);

  assert.match(saveFailure, /资源结构保存失败/);
  assert.match(saveFailure, /未将本次修改显示为成功/);
  assert.doesNotMatch(saveFailure, /资源结构已保存/);
});

test("Stage 1 empty-to-empty replacement is reported as a no-op", () => {
  assert.equal(
    resourceManagerStage1StructureSavedNotice({
      resource_item_count: 0,
      added_item_ids: [],
      removed_item_ids: [],
    }),
    "资源结构未变化：当前没有资源项",
  );
  assert.match(
    resourceManagerStage1StructureSavedNotice({
      resource_item_count: 0,
      added_item_ids: [],
      removed_item_ids: ["item-a"],
    }),
    /资源结构已保存.*删除 1 项/,
  );
});

test("Stage 1 structure window keeps a large complete directory bounded", () => {
  const nodes = Array.from({ length: 50_000 }, (_, index) => ({
    item_id: `item-${index}`,
    relative_path: `同人图/${String(index).padStart(5, "0")}.jpg`,
    parent_relative_path: "同人图",
    display_name: `${String(index).padStart(5, "0")}.jpg`,
    kind: "file" as const,
    size_bytes: 1_024,
    selected: false,
    selectable: true,
    icon: {
      fallback_kind: "unknown" as const,
      has_custom_icon: false,
      presentation_revision: 0,
    },
  }));

  const firstWindow = stage1StructureWindow(nodes, 0);
  assert.equal(firstWindow.length, 40);
  assert.equal(firstWindow[0]?.index, 0);

  const middleWindow = stage1StructureWindow(nodes, 25_000 * 35);
  assert.ok(middleWindow.length <= 40);
  assert.ok(middleWindow.some((row) => row.index === 25_000));

  const finalWindow = stage1StructureWindow(nodes, nodes.length * 35 - 620);
  assert.ok(finalWindow.length <= 40);
  assert.equal(finalWindow.at(-1)?.index, nodes.length - 1);
});

test("Stage 1 review colors use one live field rule", () => {
  const base = {
    value: null,
    draft: { mode: "unresolved" as const, replacement: "" },
  };
  assert.equal(
    resourceStage1ReviewCellTone({
      ...base,
      fieldId: "required",
      required: true,
    }),
    "blocked",
  );
  assert.equal(
    resourceStage1ReviewCellTone({
      ...base,
      fieldId: "required",
      required: true,
      draft: { mode: "not_available", replacement: "" },
    }),
    "uncertain",
  );
  assert.equal(
    resourceStage1ReviewCellTone({
      ...base,
      fieldId: "optional",
      required: false,
      draft: { mode: "not_available", replacement: "" },
    }),
    "optional",
  );
  assert.equal(
    resourceStage1ReviewCellTone({
      ...base,
      fieldId: "required",
      required: true,
      draft: { mode: "exception", replacement: "" },
    }),
    "optional",
  );
  assert.equal(
    resourceStage1ReviewCellTone({
      ...base,
      fieldId: "optional",
      required: false,
      draft: { mode: "exception", replacement: "" },
    }),
    "blocked",
  );
  const classificationOptions = [{ value: "resource.document", label: "文档" }];
  assert.equal(
    resourceStage1ReviewCellTone({
      kind: "classification",
      fieldId: "classification",
      required: true,
      value: "legacy.invalid",
      draft: { mode: "replace", replacement: "resource.document" },
      options: classificationOptions,
    }),
    "trusted",
  );
  assert.equal(
    resourceStage1ReviewCellTone({
      kind: "classification",
      fieldId: "classification",
      required: true,
      value: "resource.document",
      draft: { mode: "uncertain", replacement: "" },
      options: classificationOptions,
    }),
    "uncertain",
  );
  assert.equal(
    resourceStage1ReviewCellTone({
      kind: "classification",
      fieldId: "classification",
      required: true,
      value: "legacy.invalid",
      draft: { mode: "use_research", replacement: "" },
      options: classificationOptions,
    }),
    "blocked",
  );
  const responsibleEntitiesContract = {
    field_id: "identity.responsible_entities",
    display_name: "创作者、责任主体及角色",
    explanation: "责任主体及其角色",
    filling_requirement: "每项填写名称和角色",
    value_type: "json_object",
    cardinality: "multiple",
    minimum_values: 1,
    maximum_values: 32,
    json_object_contract: {
      allow_additional_properties: false,
      properties: [
        {
          property_id: "name",
          display_name: "名称",
          explanation: "个人或机构名称",
          filling_requirement: "填写规范名称",
          value_type: "text",
          cardinality: "single",
          minimum_values: 1,
          maximum_values: 1,
        },
        {
          property_id: "role",
          display_name: "角色",
          explanation: "承担的直接责任",
          filling_requirement: "例如作者或发行",
          value_type: "text",
          cardinality: "single",
          minimum_values: 1,
          maximum_values: 1,
        },
      ],
    },
    scope: "resource_item",
    producer: "llm",
    unknown_policy: "allowed",
    evidence_requirement: "optional",
    quality_rules: [],
    activation_profiles: [],
  } satisfies ResourceIndexPipelineFieldContract;
  assert.equal(
    resourceStage1ReviewCellTone({
      fieldId: responsibleEntitiesContract.field_id,
      required: true,
      value: [{ name: "示例工作室", role: "开发" }],
      draft: { mode: "use_research", replacement: "" },
      fieldContract: responsibleEntitiesContract,
    }),
    "trusted",
  );
  assert.equal(
    resourceStage1ReviewCellTone({
      fieldId: responsibleEntitiesContract.field_id,
      required: true,
      value: [{ name: "示例工作室" }],
      draft: { mode: "use_research", replacement: "" },
      fieldContract: responsibleEntitiesContract,
    }),
    "blocked",
  );
});

test("item rows use exact Stage2 tasks and never inherit an unrelated Stage3 task", () => {
  const summary = {
    owner_id: "owner-a",
    resource_id: 41,
    projection_revision: 7,
    facts_state: "published",
    information_state: "running",
    knowledge_state: "running",
    complete: false,
    action_required: false,
    task_states: ["running", "published"],
    task_stages: ["stage2", "stage3"],
    task_count: 3,
    updated_at_unix_ms: 1_700_000_000_000,
  } satisfies ResourceControlPlaneSummary;
  const task = (
    taskId: string,
    stage: ResourceTaskProjection["stage"],
    subject: ResourceTaskProjection["subject"],
    state: ResourceTaskProjection["state"],
  ) =>
    ({
      task_id: taskId,
      owner_id: "owner-a",
      resource_id: 41,
      stage,
      subject,
      source_kind: "test",
      source_id: taskId,
      source_revision: 1,
      generation: 2,
      state,
      attention: "none",
      progress: { completed_units: 0, total_units: 1, basis_points: 0 },
      dependency: { kind: "independent" },
      source_fence: {
        observed_sha256: null,
        current_sha256: null,
        verification: "missing",
      },
      review_id: null,
      error_code: null,
      updated_at_unix_ms: 1_700_000_000_000,
    }) satisfies ResourceTaskProjection;
  const detail = {
    summary,
    rollup: {} as ResourceControlPlaneDetail["rollup"],
    tasks: [
      task(
        "stage2-a",
        "stage2",
        { kind: "item", item_id: "item-a" },
        "published",
      ),
      task("stage3-resource", "stage3", { kind: "resource" }, "running"),
    ],
  } satisfies ResourceControlPlaneDetail;

  assert.equal(resourceStage2TaskForItem(detail, "item-a")?.state, "published");
  assert.equal(resourceStage2TaskForItem(detail, "item-b"), undefined);
  assert.equal(resourceStage2ItemHasActiveTask(detail, "item-a"), false);
  assert.equal(resourceStage2ItemHasActiveTask(detail, "item-b"), false);
  assert.equal(resourceStage2ItemBlocksStart(detail, "item-a"), true);
  assert.equal(resourceStage2ItemBlocksStart(detail, "item-b"), false);

  const published = resourceItemStageStatuses(summary, "item-a", detail);
  const missing = resourceItemStageStatuses(summary, "item-b", detail);
  assert.equal(published.information.label, "已发布");
  assert.equal(missing.information.label, "资源汇总 · 执行中");
  assert.equal(published.facts.label, "资源级 · 已发布");
  assert.equal(published.knowledge.label, "资源级 · 执行中");
});

test("only the exact active Stage2 item task blocks that item", () => {
  const activeTask = {
    task_id: "stage2-a-running",
    stage: "stage2",
    subject: { kind: "item", item_id: "item-a" },
    state: "running",
    generation: 2,
    source_revision: 1,
    updated_at_unix_ms: 1_700_000_000_000,
  } as ResourceTaskProjection;
  const stage3Task = {
    task_id: "stage3-resource-running",
    stage: "stage3",
    subject: { kind: "resource" },
    state: "running",
    generation: 2,
    source_revision: 1,
    updated_at_unix_ms: 1_700_000_000_001,
  } as ResourceTaskProjection;
  const detail = {
    tasks: [activeTask, stage3Task],
  } as ResourceControlPlaneDetail;

  assert.equal(resourceStage2ItemHasActiveTask(detail, "item-a"), true);
  assert.equal(resourceStage2ItemHasActiveTask(detail, "item-b"), false);
  assert.equal(resourceStage2ItemBlocksStart(detail, "item-a"), true);
  assert.equal(resourceStage2ItemBlocksStart(detail, "item-b"), false);
});

test("classification mode mirrors the completed fact-stage gate", () => {
  const eligible = {
    status: 2,
    is_latest: true,
    index_stage: completedFactStage(),
  } as const;
  assert.equal(resourceManagerCanEnterClassificationStage(eligible), true);
  assert.equal(
    resourceManagerAutomaticIndexCandidateCount(
      [eligible],
      "classification_pipeline",
    ),
    1,
  );
  assert.equal(
    resourceManagerAutomaticIndexCandidateCount(
      [eligible],
      "classification_pipeline",
      new Set(),
    ),
    0,
  );
  assert.equal(
    resourceManagerAutomaticIndexCandidateCount(
      [eligible],
      "classification_pipeline",
      new Set(["resource.document"]),
    ),
    1,
  );

  const completed = structuredClone(eligible);
  completed.index_stage.receipts.classifications.push({
    receipt_id: "receipt-classification",
    run_id: "run-classification",
    status: "completed",
    fact_snapshot_revision: 3,
    fact_snapshot_sha256: "b".repeat(64),
    pipeline_id: "resource.index_pipeline.document_text",
    pipeline_version: 1,
    item_ids: ["item-a"],
    completed_at_unix_ms: 12,
  });
  assert.equal(
    resourceManagerAutomaticIndexCandidateCount(
      [completed],
      "classification_pipeline",
    ),
    0,
  );
});

test("fact review treats terminal unavailable facts as complete", () => {
  const resource = {
    entry_id: "entry-a",
    index_stage: completedFactStage(),
  } as ResourceManagerResourceInfo;
  assert.equal(resourceManagerRequiresFactReview(resource), false);
  const unavailable = structuredClone(resource);
  const optionalFact =
    unavailable.index_stage.fact_snapshot?.generated_values[0]?.value;
  assert.ok(optionalFact);
  (optionalFact as unknown as { status: string }).status = "not_available";
  optionalFact.values = [];
  assert.equal(resourceManagerRequiresFactReview(unavailable), false);
  assert.equal(
    resourceManagerReviewRowRequiresInput(unavailable, "item-a"),
    false,
  );
  const mandatoryUnavailable = structuredClone(unavailable);
  const mandatoryFact =
    mandatoryUnavailable.index_stage.fact_snapshot?.generated_values[0]?.value;
  assert.ok(mandatoryFact);
  mandatoryFact.field_id = "fact.official_original_names";
  assert.equal(
    resourceManagerReviewRowRequiresInput(mandatoryUnavailable, "item-a"),
    true,
  );

  const unresolved = structuredClone(resource);
  const generated =
    unresolved.index_stage.fact_snapshot?.classifications[0]?.generated;
  if (generated === undefined)
    throw new Error("classification fixture missing");
  generated.status = "needs_confirmation";
  generated.classification_id = null;
  generated.confidence_basis_points = null;
  assert.equal(resourceManagerRequiresFactReview(unresolved), true);
});

test("fact review marks only the resource item that still needs input", () => {
  const resource = {
    index_stage: completedFactStage(),
  } as ResourceManagerResourceInfo;
  const classification = resource.index_stage.fact_snapshot?.classifications[0];
  assert.ok(classification);
  classification.generated.status = "unknown";
  classification.generated.classification_id = null;

  assert.equal(resourceManagerRequiresFactReview(resource), true);
  assert.equal(resourceManagerReviewRowRequiresInput(resource, "item-a"), true);
  assert.equal(
    resourceManagerReviewRowRequiresInputWithDraft(resource, "item-a", {
      entryId: "entry-a",
      itemId: "item-a",
      fieldDrafts: {},
      classificationTouched: true,
      classificationId: "resource.document",
    }),
    false,
  );
  assert.equal(resourceManagerReviewRowRequiresInput(resource, null), false);
});

test("fact review treats blank known text as unresolved and only explicit unavailable as complete", () => {
  const resource = {
    entry_id: "entry-a",
    index_stage: completedFactStage(),
  } as ResourceManagerResourceInfo;
  const generated =
    resource.index_stage.fact_snapshot?.generated_values[0]?.value;
  assert.ok(generated);
  generated.status = "needs_confirmation";
  generated.values = [];

  const draftBase = {
    entryId: "entry-a",
    itemId: "item-a",
    classificationTouched: false,
    classificationId: null,
  } as const;
  assert.equal(
    resourceManagerReviewRowRequiresInputWithDraft(resource, "item-a", {
      ...draftBase,
      fieldDrafts: {
        "item.title": { status: "known", value: "   " },
      },
    }),
    true,
  );
  assert.equal(
    resourceManagerReviewRowRequiresInputWithDraft(resource, "item-a", {
      ...draftBase,
      fieldDrafts: {
        "item.title": { status: "not_available", value: "" },
      },
    }),
    false,
  );
});

test("fact patch request binds fact, document, and generation revisions", () => {
  const request = resourceManagerFactPatchRequest(
    {
      entry_id: "entry-a",
      index_document_revision: 7,
      index_stage: completedFactStage(),
    },
    [],
    [
      {
        item_id: "item-a",
        replacement: null,
        provenance: {
          kind: "human_override",
          producer_id: "resource.manager.ui",
          run_id: null,
          model_ref: null,
          source_urls: [],
          recorded_at_unix_ms: 20,
        },
      },
    ],
  );
  assert.deepEqual(request, {
    entry_id: "entry-a",
    precondition: {
      target_type: "yichen.resource_index.fact_snapshot",
      target_id: "entry-a",
      expected_revision: 3,
    },
    expected_document_revision: 7,
    expected_generation: 2,
    field_overrides: [],
    classification_overrides: [
      {
        item_id: "item-a",
        replacement: null,
        provenance: {
          kind: "human_override",
          producer_id: "resource.manager.ui",
          run_id: null,
          model_ref: null,
          source_urls: [],
          recorded_at_unix_ms: 20,
        },
      },
    ],
    item_instruction_updates: [],
  });
});

test("fact patch request saves one item-owned indexing note through the same CAS path", () => {
  const request = resourceManagerFactPatchRequest(
    {
      entry_id: "entry-a",
      index_document_revision: 7,
      index_stage: completedFactStage(),
    },
    [],
    [],
    [{ item_id: "item-a", indexing_note: "优先核对日文原名" }],
  );
  assert.ok(request);
  assert.deepEqual(
    (
      request as unknown as {
        item_instruction_updates: unknown;
      }
    ).item_instruction_updates,
    [{ item_id: "item-a", indexing_note: "优先核对日文原名" }],
  );
  assert.equal(request.precondition.expected_revision, 3);
  assert.equal(request.expected_document_revision, 7);
});

test("fact detail keeps script values read-only and model values editable", () => {
  const stage = completedFactStage();
  stage.fact_snapshot?.script_values.push({
    item_id: "item-a",
    value: {
      field_id: "item.detected_format",
      status: "unknown",
      values: [],
      evidence_urls: [],
    },
    provenance: {
      kind: "script",
      producer_id: "resource.probe.test",
      run_id: "run-facts",
      model_ref: null,
      source_urls: [],
      recorded_at_unix_ms: 10,
    },
  });
  stage.fact_snapshot?.script_values.push({
    item_id: "item-a",
    value: {
      field_id: "item.optional_release_label",
      status: "not_available",
      values: [],
      evidence_urls: [],
    },
    provenance: {
      kind: "script",
      producer_id: "resource.probe.test",
      run_id: "run-facts",
      model_ref: null,
      source_urls: [],
      recorded_at_unix_ms: 10,
    },
  } as unknown as NonNullable<
    typeof stage.fact_snapshot
  >["script_values"][number]);
  const resource = {
    entry_id: "entry-a",
    index_stage: stage,
    items: [
      {
        item_id: "item-a",
        llm_semantics: { name: "Test item" },
      },
    ],
  } as unknown as ResourceManagerResourceInfo;
  const html = renderToStaticMarkup(
    <ResourceStageFacts
      resource={resource}
      factFieldDefinitions={[]}
      busy={false}
      onPatch={async () => {
        throw new Error("not called while rendering");
      }}
    />,
  );
  assert.match(html, />第一阶段事实索引</);
  assert.match(html, />脚本 · resource.probe.test</);
  assert.match(html, />模型生成 · resource.fact.test</);
  assert.match(html, />无法确定</);
  assert.match(html, /resource-manager__fact-status--unresolved/);
  assert.match(html, /<span>暂无<\/span>/);
  assert.match(html, />保存修正</);
  assert.equal(html.match(/<textarea/g)?.length, 1);

  const reviewHtml = renderToStaticMarkup(
    <ResourceStageFacts
      resource={resource}
      itemId="item-a"
      factFieldDefinitions={[]}
      busy={false}
      reviewMode={true}
      reviewFieldDrafts={{
        "item.title": { status: "known", value: "审查草稿" },
      }}
      onReviewFieldChange={() => undefined}
      onReviewFieldReset={() => undefined}
      onPatch={async () => {
        throw new Error("review rendering must not expose direct patch");
      }}
    />,
  );
  assert.match(reviewHtml, /审查草稿/);
  assert.match(reviewHtml, />恢复本轮初始值</);
  assert.match(reviewHtml, /LLM 自身填写（无外部引用）/);
  assert.doesNotMatch(reviewHtml, />保存修正</);
});

test("review detail distinguishes missing, empty, accepted, rejected, and failed search diagnostics", () => {
  const common = {
    targetItemId: "item-a",
    fieldDefinitions: [
      {
        field_id: "fact.creators",
        display_name: "创作/制作/出版/发行主体",
      },
    ],
  } as const;
  const historical = renderToStaticMarkup(
    <ResourceReviewSearchDiagnostics {...common} diagnostics={undefined} />,
  );
  assert.match(historical, /历史任务未保留检索诊断/);

  const noSearch = renderToStaticMarkup(
    <ResourceReviewSearchDiagnostics
      {...common}
      diagnostics={{
        origin_run_id: "run-a",
        source_fingerprint_sha256: "a".repeat(64),
        total_search_count: 0,
        omitted_search_count: 0,
        searches: [],
      }}
    />,
  );
  assert.match(noSearch, /本次索引没有执行网络搜索/);
  assert.doesNotMatch(noSearch, /历史任务未保留/);

  const diagnostics: ResourceIndexReviewSearchDiagnostics = {
    origin_run_id: "run-a",
    source_fingerprint_sha256: "a".repeat(64),
    total_search_count: 4,
    omitted_search_count: 0,
    searches: [
      {
        sequence: 1,
        target_item_id: "item-a",
        kind: "broad",
        query_origin: "legacy_unknown",
        covered_field_ids: ["fact.creators"],
        query: "CPU-Z developer publisher country",
        provider: "so360_html",
        outcome: "evidence_found",
        relevance_mode: "evaluated",
        attempt_count: 1,
        completed_at_unix_ms: 20,
        provider_truncated: false,
        raw_result_count: 2,
        evidence_accepted_result_count: 1,
        rejected_result_count: 1,
        omitted_result_summary_count: 0,
        result_summaries: [
          {
            rank: 1,
            title: "CPU-Z developer Franck Delattre",
            url: "https://example.com/cpu-z-developer",
            snippet:
              "CPU-Z is developed by CPUID founder Franck Delattre in France.",
            disposition: "evidence_accepted",
          },
          {
            rank: 2,
            title: "Unrelated CPU benchmark",
            url: "https://example.com/unrelated",
            snippet: "A benchmark that is not the CPU-Z publisher.",
            disposition: "rejected",
            reason_code: "resource_search.off_topic",
          },
        ],
      },
      {
        sequence: 2,
        target_item_id: "item-a",
        kind: "targeted",
        query_origin: "targeted_followup",
        covered_field_ids: ["fact.creators"],
        query: "CPU-Z publisher official",
        provider: "deepseek_api",
        outcome: "all_results_rejected",
        relevance_mode: "evaluated",
        attempt_count: 1,
        completed_at_unix_ms: 21,
        provider_truncated: false,
        raw_result_count: 1,
        evidence_accepted_result_count: 0,
        rejected_result_count: 1,
        omitted_result_summary_count: 0,
        result_summaries: [
          {
            rank: 1,
            title: "CPU utility download mirror",
            url: "https://example.com/download",
            snippet: "Third-party download page without publisher evidence.",
            disposition: "rejected",
            reason_code: "resource_search.untrusted_source",
          },
        ],
      },
      {
        sequence: 3,
        target_item_id: "item-a",
        kind: "targeted",
        query_origin: "targeted_followup",
        covered_field_ids: ["fact.creators"],
        query: "CPU-Z company origin",
        outcome: "search_failed",
        relevance_mode: "evaluated",
        attempt_count: 3,
        last_error_code: "resource_search.provider_failed",
        completed_at_unix_ms: 22,
        provider_truncated: false,
        raw_result_count: 0,
        evidence_accepted_result_count: 0,
        rejected_result_count: 0,
        omitted_result_summary_count: 0,
        result_summaries: [],
      },
      {
        sequence: 4,
        target_item_id: "item-a",
        kind: "targeted",
        query_origin: "targeted_followup",
        covered_field_ids: ["fact.creators"],
        query: "CPU-Z legal publisher",
        provider: "so360_html",
        outcome: "no_results",
        relevance_mode: "evaluated",
        attempt_count: 1,
        completed_at_unix_ms: 23,
        provider_truncated: false,
        raw_result_count: 0,
        evidence_accepted_result_count: 0,
        rejected_result_count: 0,
        omitted_result_summary_count: 0,
        result_summaries: [],
      },
    ],
  };
  const detail = renderToStaticMarkup(
    <ResourceReviewSearchDiagnostics {...common} diagnostics={diagnostics} />,
  );
  assert.doesNotMatch(detail, /data-review-denied/);
  assert.match(detail, /找到可用证据/);
  assert.match(detail, /搜索结果全部未采用/);
  assert.match(detail, /搜索失败/);
  assert.match(detail, /未返回搜索结果/);
  assert.match(detail, /创作\/制作\/出版\/发行主体/);
  assert.match(detail, /CPU-Z developer publisher country/);
  assert.match(detail, /CPUID founder Franck Delattre in France/);
  assert.match(detail, /href="https:\/\/example.com\/cpu-z-developer"/);
  assert.match(detail, />https:\/\/example.com\/cpu-z-developer</);
  assert.match(detail, />已采用</);
  assert.match(detail, />未采用</);
  assert.match(detail, /resource_search\.off_topic/);
  assert.match(detail, /resource_search\.provider_failed/);
});

test("fact detail exposes the eight current Stage 1 identity fields", () => {
  const definitions = resourceFactFieldDefinitions([]);
  assert.deepEqual(
    definitions.map((definition) => definition.field_id),
    [
      "identity.original_title",
      "identity.translated_titles",
      "identity.short_or_former_titles",
      "identity.responsible_entities",
      "identity.edition_or_version",
      "identity.release_time",
      "identity.parent_works",
      "identity.stable_identifiers",
    ],
  );
  assert.equal(definitions[0]?.display_name, "原名");
  assert.equal(definitions[1]?.display_name, "官方、民间正式翻译名（多语言）");
});

test("classification review shows rationale, confidence, and explicit citation status", () => {
  const snapshot = completedFactStage().fact_snapshot;
  assert.notEqual(snapshot, null);
  if (snapshot === null) throw new Error("expected fact snapshot");
  const classification = snapshot.classifications[0]?.generated;
  assert.ok(classification);

  const withoutExternal = renderToStaticMarkup(
    <ResourceClassificationEvidence classification={classification} />,
  );
  assert.match(withoutExternal, /Document evidence/);
  assert.match(withoutExternal, /90%/);
  assert.match(withoutExternal, /LLM 自身填写（无外部引用）/);

  const withExternal = renderToStaticMarkup(
    <ResourceClassificationEvidence
      classification={{
        ...classification,
        provenance: {
          ...classification.provenance,
          source_urls: ["https://example.com/classification"],
        },
      }}
    />,
  );
  assert.ok(withExternal.includes("https://example.com/classification"));
  assert.doesNotMatch(withExternal, /无外部引用/);
});

test("direct Stage 1 settings show five editable prompts and the unified field contract", () => {
  const commonConstraints =
    "只使用当前资源和工具可核实的信息；所有结果必须写入冻结结构。";
  const prompt = (
    promptId: string,
    displayName: string,
    taskTemplate: string,
  ) => ({
    prompt_id: promptId,
    display_name: displayName,
    task_template: taskTemplate,
    version: 2,
    content_sha256: "a".repeat(64),
  });
  const catalog = {
    schema_id: "yichen.resource.stage1_direct.prompt_catalog",
    schema_version: 1,
    revision: 4,
    common_constraints: commonConstraints,
    templates: [
      prompt("stage1.boundary", "资源边界判断", "检查目录并填写资源清单。"),
      prompt("stage1.classification", "最终分类", "最后填写分类。"),
      prompt(
        "stage1.consistency_review",
        "统一事实一致性审查",
        "检查全部事实是否属于同一资源。",
      ),
      prompt(
        "stage1.dirty_followup",
        "脏格定向补查",
        "只补查暂无和不确定字段。",
      ),
      prompt("stage1.fact", "统一事实研究", "先研究当前资源是什么。"),
    ],
  };
  const fieldContracts = [
    {
      field_id: "identity.original_title",
      display_name: "原名",
      explanation: "当前资源在原始语言中正式使用的名称。",
      filling_requirement: "格式为一个字符串；不得混入翻译名、简称或旧称。",
      value_type: "text",
      cardinality: "single",
      minimum_values: 1,
      maximum_values: 1,
      json_object_contract: null,
    },
  ];
  const html = renderToStaticMarkup(
    <ResourceStage1DirectSettings
      catalog={catalog as never}
      workflow={null}
      fieldContracts={fieldContracts as never}
      taskTimeoutSeconds={1_200}
      drafts={{}}
      busy={false}
      schemeAvailable={true}
      changedEdits={[]}
      draftsValid={true}
      onDraftChange={() => undefined}
      onSaveTaskTimeout={() => undefined}
      onSave={() => undefined}
      onRestoreDefaults={() => undefined}
    />,
  );

  assert.match(html, /aria-label="第一阶段公共约束"/);
  assert.match(html, new RegExp(commonConstraints));
  assert.match(html, /由系统保护，每个长链节点都会自动附加/);
  assert.match(html, /aria-label="第一阶段统一事实字段"/);
  assert.match(html, /identity\.original_title/);
  assert.match(html, /当前资源在原始语言中正式使用的名称/);
  assert.doesNotMatch(html, />字段方案</);
  assert.match(html, />第一阶段任务总时限</);
  assert.match(html, /value="20"/);
  assert.equal(html.match(/<textarea/g)?.length, 5);
  assert.match(html, />恢复默认</);
  const boundaryIndex = html.indexOf("资源边界判断");
  const factIndex = html.indexOf("统一事实研究");
  const dirtyIndex = html.indexOf("脏格定向补查");
  const consistencyIndex = html.indexOf("统一事实一致性审查");
  const classificationIndex = html.indexOf("最终分类");
  assert.ok(boundaryIndex < factIndex);
  assert.ok(factIndex < dirtyIndex);
  assert.ok(dirtyIndex < consistencyIndex);
  assert.ok(consistencyIndex < classificationIndex);
  assert.doesNotMatch(html, /示例|例如|例：/);
  assert.doesNotMatch(html, /第一阶段兼容流程提示词/);
  assert.equal(resourceStage1TaskTimeoutMinutesIsValid(1), true);
  assert.equal(resourceStage1TaskTimeoutMinutesIsValid(1_440), true);
  assert.equal(resourceStage1TaskTimeoutMinutesIsValid(0), false);
  assert.equal(resourceStage1TaskTimeoutMinutesIsValid(20.5), false);
});

test("direct Stage 1 prompt drafts accept the saved and restored server catalog as truth", () => {
  const template = (version: number, taskTemplate: string, digest: string) => ({
    prompt_id: "stage1.fact",
    display_name: "统一事实研究",
    task_template: taskTemplate,
    version,
    content_sha256: digest.repeat(64),
  });
  const catalog = (
    revision: number,
    currentTemplate: ReturnType<typeof template>,
  ) => ({
    schema_id: "yichen.resource.stage1_direct.prompt_catalog",
    schema_version: 1,
    revision,
    common_constraints: "公共约束",
    templates: [currentTemplate],
  });
  const initialCatalog = catalog(1, template(1, "服务端原文", "a"));
  const initialDrafts = stage1DirectPromptDraftsForCatalog(
    initialCatalog as never,
    null,
    {},
  );
  const editedDrafts = {
    ...initialDrafts,
    "stage1.fact": {
      ...initialDrafts["stage1.fact"],
      task_template: "用户保存的正文",
    },
  };

  const savedCatalog = catalog(2, template(2, "用户保存的正文", "b"));
  const draftsAfterSave = stage1DirectPromptDraftsForCatalog(
    savedCatalog as never,
    initialCatalog as never,
    editedDrafts as never,
  );
  assert.deepEqual(draftsAfterSave["stage1.fact"], {
    prompt_id: "stage1.fact",
    expected_version: 2,
    task_template: "用户保存的正文",
  });
  assert.equal(
    stage1DirectPromptEditDiffers(
      savedCatalog.templates[0] as never,
      draftsAfterSave["stage1.fact"] as never,
    ),
    false,
  );

  const localDraftAfterSave = {
    ...draftsAfterSave,
    "stage1.fact": {
      ...draftsAfterSave["stage1.fact"],
      task_template: "尚未保存的下一次编辑",
    },
  };
  const unchangedCatalogRefresh = catalog(
    3,
    template(2, "用户保存的正文", "b"),
  );
  const draftsAfterUnrelatedRefresh = stage1DirectPromptDraftsForCatalog(
    unchangedCatalogRefresh as never,
    savedCatalog as never,
    localDraftAfterSave as never,
  );
  assert.equal(
    draftsAfterUnrelatedRefresh["stage1.fact"]?.task_template,
    "尚未保存的下一次编辑",
  );

  const restoredCatalog = catalog(4, template(3, "后端默认正文", "c"));
  const draftsAfterRestore = stage1DirectPromptDraftsForCatalog(
    restoredCatalog as never,
    unchangedCatalogRefresh as never,
    draftsAfterUnrelatedRefresh as never,
  );
  assert.deepEqual(draftsAfterRestore["stage1.fact"], {
    prompt_id: "stage1.fact",
    expected_version: 3,
    task_template: "后端默认正文",
  });
  assert.equal(
    stage1DirectPromptEditDiffers(
      restoredCatalog.templates[0] as never,
      draftsAfterRestore["stage1.fact"] as never,
    ),
    false,
  );
});

test("direct Stage 1 prompt limit counts UTF-8 bytes", () => {
  const edit = (taskTemplate: string) => ({
    prompt_id: "stage1.fact",
    expected_version: 1,
    task_template: taskTemplate,
  });
  const exactChineseBoundary = "中".repeat(8_192);

  assert.equal(resourceStage1DirectPromptUtf8ByteLength("中"), 3);
  assert.equal(
    resourceStage1DirectPromptUtf8ByteLength(exactChineseBoundary),
    24 * 1_024,
  );
  assert.equal(stage1DirectPromptEditIsValid(edit(exactChineseBoundary)), true);
  assert.equal(
    stage1DirectPromptEditIsValid(edit(`${exactChineseBoundary}a`)),
    false,
  );
  assert.equal(stage1DirectPromptEditIsValid(edit("有效\0无效")), false);
});

test("multiple fact drafts use one visible value per line and serialize as arrays", () => {
  const value = {
    field_id: "fact.translated_names",
    status: "known",
    values: ["艾尔登法环", "Elden Ring", "エルデンリング"],
    evidence_urls: [],
  } as Parameters<typeof factDraftValue>[0];

  assert.equal(
    factDraftValue(value, "multiple"),
    "艾尔登法环\nElden Ring\nエルデンリング",
  );
  assert.deepEqual(
    factReplacementFromDraft(
      "fact.translated_names",
      "艾尔登法环\nElden Ring\nエルデンリング",
      "multiple",
    ).values,
    ["艾尔登法环", "Elden Ring", "エルデンリング"],
  );
  assert.deepEqual(
    factReplacementFromDraft(
      "fact.translated_names",
      '["艾尔登法环","エルデンリング"]',
      "multiple",
    ).values,
    ["艾尔登法环", "エルデンリング"],
  );
  assert.deepEqual(
    factReplacementFromDraft("fact.series", "Souls", "single").values,
    ["Souls"],
  );
});

test("review fact columns follow the Stage 1 identity order and hide the separate original-title column", () => {
  const contract = (field_id: string, display_name: string) => ({
    field_id,
    display_name,
    cardinality: "multiple",
    value_type: "text",
    minimum_values: 1,
    maximum_values: 16,
    scope: "item",
    not_available_allowed: true,
    explanation: "说明",
    filling_requirement: "要求",
    unknown_policy: "allow_unknown",
    options: [],
  });
  const unit = {
    kind: "fact",
    frozen_schema: {
      field_contracts: [
        contract("identity.stable_identifiers", "稳定公开标识"),
        contract("identity.release_time", "发行时间"),
        contract("identity.responsible_entities", "责任主体"),
        contract("identity.translated_titles", "翻译名"),
        contract("identity.original_title", "原名"),
      ],
    },
    fact_snapshot: {
      generated_values: [],
      human_overrides: [],
      required_facts: [],
    },
  } as unknown as Extract<ResourceIndexReviewUnitView, { kind: "fact" }>;

  assert.deepEqual(
    resourceIndexReviewFactFieldColumns([unit]).map((field) => field.field_id),
    [
      "identity.translated_titles",
      "identity.responsible_entities",
      "identity.release_time",
      "identity.stable_identifiers",
    ],
  );
});

test("resource item indexing note keeps the persisted item value and builds a revision-bound request", () => {
  const item = {
    item_id: "item-a",
    indexing_note: "优先核对日文原名",
  } as unknown as ResourceManagerResourceInfo["items"][number];
  const resource = {
    entry_id: "entry-a",
    index_document_revision: 7,
  } as ResourceManagerResourceInfo;

  assert.equal(resourceItemIndexingNote(item), "优先核对日文原名");
  assert.equal(resourceItemIndexingNoteIsValid(""), true);
  assert.equal(resourceItemIndexingNoteIsValid("\0"), false);
  assert.equal(resourceItemIndexingNoteIsValid("a".repeat(8_193)), false);
  assert.deepEqual(
    resourceItemIndexingNoteUpdateRequest(resource, item, "只使用明确来源"),
    {
      entry_id: "entry-a",
      item_id: "item-a",
      expected_document_revision: 7,
      indexing_note: "只使用明确来源",
    },
  );
});

test("fact patch runtime uses the dedicated CAS command", async () => {
  const previousWindow = globalThis.window;
  Object.defineProperty(globalThis, "window", {
    value: globalThis,
    configurable: true,
  });
  const stage = completedFactStage();
  const request = resourceManagerFactPatchRequest(
    {
      entry_id: "entry-a",
      index_document_revision: 7,
      index_stage: stage,
    },
    [],
    [
      {
        item_id: "item-a",
        replacement: null,
        provenance: {
          kind: "human_override",
          producer_id: "resource.manager.ui",
          run_id: null,
          model_ref: null,
          source_urls: [],
          recorded_at_unix_ms: 20,
        },
      },
    ],
  );
  assert.notEqual(request, null);
  if (request === null) throw new Error("expected a fact patch request");
  mockIPC((command, payload) => {
    assert.equal(command, "resource_manager_index_fact_patch");
    const envelope = payload as { request: Record<string, unknown> };
    assert.equal(envelope.request.command, "resource.manager_index_fact_patch");
    assert.deepEqual(envelope.request.payload, request);
    return {
      protocol_version: envelope.request.protocol_version,
      trace: envelope.request.trace,
      command_id: envelope.request.command_id,
      outcome: {
        status: "succeeded",
        data: {
          disposition: "applied",
          document_revision: 8,
          snapshot: stage.fact_snapshot,
          conflict: null,
        },
      },
    };
  });
  try {
    const result = await resourceManagerRuntime.patchIndexFacts(request);
    assert.equal(result.disposition, "applied");
    assert.equal(result.document_revision, 8);
  } finally {
    clearMocks();
    if (previousWindow === undefined) {
      Reflect.deleteProperty(globalThis, "window");
    } else {
      Object.defineProperty(globalThis, "window", {
        value: previousWindow,
        configurable: true,
      });
    }
  }
});

test("credential tutorial confirms the managed-folder copy workflow", () => {
  const html = renderToStaticMarkup(
    <ResourceCredentialTutorialDialog
      busy={false}
      onClose={() => undefined}
      onConfirm={() => undefined}
    />,
  );

  assert.match(html, />获取资源凭证</);
  assert.match(html, /请将空白模板复制到目标资源文件夹/);
  assert.match(html, /首次扫描会为副本领取资源 ID/);
  assert.match(html, /每份模板副本在首次引入时领取独立身份/);
  assert.match(html, />确认并打开文件夹</);
  assert.deepEqual(resourceManagerCredentialAcquireRequest(), {});
});

test("credential confirmation invokes only the managed acquire command", async () => {
  const previousWindow = globalThis.window;
  Object.defineProperty(globalThis, "window", {
    value: globalThis,
    configurable: true,
  });
  mockIPC((command, payload) => {
    assert.equal(command, "resource_manager_credential_acquire");
    const request = (payload as { request: Record<string, unknown> }).request;
    assert.equal(request.command, "resource.manager_credential_acquire");
    assert.deepEqual(request.payload, {});
    return {
      protocol_version: request.protocol_version,
      trace: request.trace,
      command_id: request.command_id,
      outcome: {
        status: "succeeded",
        data: {
          status: "completed",
          credential_file_name: "resource-credential-template.ycr",
          output_directory: "C:\\YiChen\\credentials\\person-hash",
        },
      },
    };
  });
  try {
    const result = await resourceManagerRuntime.acquireCredential({});
    assert.equal(
      result.credential_file_name,
      "resource-credential-template.ycr",
    );
  } finally {
    clearMocks();
    if (previousWindow === undefined) {
      Reflect.deleteProperty(globalThis, "window");
    } else {
      Object.defineProperty(globalThis, "window", {
        value: previousWindow,
        configurable: true,
      });
    }
  }
});

test("automatic and selected package starts share one Stage 1 request shape", () => {
  const automatic = renderToStaticMarkup(
    <ResourceIndexConfirmationDialog
      action="automatic"
      resourceCount={3}
      busy={false}
      onClose={() => undefined}
      onConfirm={() => undefined}
    />,
  );
  const selected = renderToStaticMarkup(
    <ResourceIndexConfirmationDialog
      action="start_selected"
      resourceCount={2}
      busy={false}
      onClose={() => undefined}
      onConfirm={() => undefined}
    />,
  );

  for (const html of [automatic, selected]) {
    assert.match(html, new RegExp(INDEX_CONFIRMATION_WARNING));
    assert.doesNotMatch(html, /当前提示词|针对第一阶段全部资源项的附加要求/);
    assert.match(html, />确认执行</);
  }
  assert.match(automatic, />确认开始索引</);
  assert.match(selected, />确认开始索引</);

  const scope = {
    scan_scope_id: "resource-catalog",
    root_display_name: "Resource catalog",
    activated_at_unix_ms: 1,
    generation: 7,
  };
  assert.deepEqual(
    resourceManagerAutomaticIndexRequest(scope, "保留原始语言", 4, 9),
    {
      scan_scope_id: "resource-catalog",
      expected_generation: 7,
      prompt: "保留原始语言",
      execution_mode: "automatic",
      stage1_structure_only: false,
      force: false,
      expected_scheme_revision: 4,
      expected_binding_revision: 9,
      selections: [],
    },
  );
  const resources = [
    {
      entry_id: "entry-a",
      record_revision: 2,
      items: [{ item_id: "item-a" }, { item_id: "item-b" }],
    },
  ] as unknown as ResourceManagerResourceInfo[];
  const packageSelection = resourceManagerStage1PackageSelections(
    resources,
    new Set(["entry-a"]),
    new Set([
      resourceItemSelectionKey("entry-a", "item-a"),
      resourceItemSelectionKey("entry-a", "item-b"),
    ]),
  );
  assert.deepEqual(
    resourceManagerAutomaticIndexRequest(
      scope,
      "保留原始语言",
      4,
      9,
      "facts_only",
      packageSelection,
    ),
    {
      scan_scope_id: "resource-catalog",
      expected_generation: 7,
      prompt: "保留原始语言",
      execution_mode: "facts_only",
      stage1_structure_only: false,
      force: false,
      expected_scheme_revision: 4,
      expected_binding_revision: 9,
      selections: [
        {
          entry_id: "entry-a",
          expected_revision: 2,
          target_item_ids: ["item-a", "item-b"],
        },
      ],
    },
  );
  assert.deepEqual(
    resourceManagerAutomaticIndexRequest(
      scope,
      "",
      4,
      9,
      "facts_only",
      [],
      true,
    ),
    {
      scan_scope_id: "resource-catalog",
      expected_generation: 7,
      prompt: "",
      execution_mode: "facts_only",
      stage1_structure_only: true,
      force: false,
      expected_scheme_revision: 4,
      expected_binding_revision: 9,
      selections: [],
    },
  );
  assert.equal(
    resourceManagerAutomaticIndexRequest(
      scope,
      "",
      4,
      0,
      "facts_only",
      packageSelection,
      true,
      true,
    ).force,
    true,
  );
  assert.deepEqual(
    resourceManagerStage1PackageSelections(
      resources,
      new Set(["entry-a"]),
      new Set([resourceItemSelectionKey("entry-a", "item-b")]),
    ),
    [
      {
        entry_id: "entry-a",
        expected_revision: 2,
        target_item_ids: ["item-b"],
      },
    ],
  );
});

test("one package with two targeted items makes one ordinary Stage 1 submission", async () => {
  const previousWindow = globalThis.window;
  Object.defineProperty(globalThis, "window", {
    value: globalThis,
    configurable: true,
  });
  let submissionCount = 0;
  mockIPC((command, payload) => {
    submissionCount += 1;
    assert.equal(command, "resource_manager_index");
    const envelope = payload as { request: Record<string, unknown> };
    assert.equal(envelope.request.command, "resource.manager_index");
    assert.deepEqual(envelope.request.payload, {
      scan_scope_id: "resource-catalog",
      expected_generation: 7,
      prompt: "",
      execution_mode: "facts_only",
      stage1_structure_only: false,
      force: false,
      expected_scheme_revision: 4,
      expected_binding_revision: 9,
      selections: [
        {
          entry_id: "entry-a",
          expected_revision: 2,
          target_item_ids: ["item-a", "item-b"],
        },
      ],
    });
    return {
      protocol_version: envelope.request.protocol_version,
      trace: envelope.request.trace,
      command_id: envelope.request.command_id,
      outcome: {
        status: "succeeded",
        data: { batches: [], runs: [] },
      },
    };
  });
  try {
    await resourceManagerRuntime.index(
      resourceManagerAutomaticIndexRequest(
        {
          scan_scope_id: "resource-catalog",
          root_display_name: "Resource catalog",
          activated_at_unix_ms: 1,
          generation: 7,
        },
        "",
        4,
        9,
        "facts_only",
        [
          {
            entry_id: "entry-a",
            expected_revision: 2,
            target_item_ids: ["item-a", "item-b"],
          },
        ],
      ),
    );
    assert.equal(submissionCount, 1);
  } finally {
    clearMocks();
    if (previousWindow === undefined) {
      Reflect.deleteProperty(globalThis, "window");
    } else {
      Object.defineProperty(globalThis, "window", {
        value: previousWindow,
        configurable: true,
      });
    }
  }
});

test("forced structure reindex keeps whole-package selections on the shared index command", () => {
  const request = resourceManagerAutomaticIndexRequest(
    {
      scan_scope_id: "resource-catalog",
      root_display_name: "Resource catalog",
      activated_at_unix_ms: 1,
      generation: 7,
    },
    "",
    4,
    0,
    "facts_only",
    [
      {
        entry_id: "entry-a",
        expected_revision: 2,
        target_item_ids: [],
      },
    ],
    true,
    true,
  );

  assert.deepEqual(request, {
    scan_scope_id: "resource-catalog",
    expected_generation: 7,
    prompt: "",
    execution_mode: "facts_only",
    stage1_structure_only: true,
    force: true,
    expected_scheme_revision: 4,
    expected_binding_revision: 0,
    selections: [
      {
        entry_id: "entry-a",
        expected_revision: 2,
        target_item_ids: [],
      },
    ],
  });
});

test("missing records require an explicit checked selection and confirmation", () => {
  const scope = {
    scan_scope_id: "resource-catalog",
    root_display_name: "Resource catalog",
    activated_at_unix_ms: 1,
    generation: 7,
  };
  assert.deepEqual(
    resourceManagerRemoveMissingRequest(
      scope,
      [
        {
          entry_id: "entry-a",
          record_revision: 2,
          source_issue: "credential_missing",
        },
        {
          entry_id: "entry-b",
          record_revision: 5,
          source_issue: null,
        },
      ],
      new Set(["entry-a", "entry-b"]),
    ),
    {
      scan_scope_id: "resource-catalog",
      expected_generation: 7,
      selections: [{ entry_id: "entry-a", expected_revision: 2 }],
    },
  );

  const html = renderToStaticMarkup(
    <ResourceRemoveMissingDialog
      resourceCount={1}
      busy={false}
      onClose={() => undefined}
      onConfirm={() => undefined}
    />,
  );
  assert.match(html, />删除缺失记录</);
  assert.match(html, /不会删除磁盘目录、资源凭证、资源文件或历史索引任务/);
  assert.match(html, />确认删除记录</);
});

test("missing record runtime uses the dedicated non-physical-delete command", async () => {
  const previousWindow = globalThis.window;
  Object.defineProperty(globalThis, "window", {
    value: globalThis,
    configurable: true,
  });
  mockIPC((command, payload) => {
    assert.equal(command, "resource_manager_remove_missing");
    const request = (payload as { request: Record<string, unknown> }).request;
    assert.equal(request.command, "resource.manager_remove_missing");
    assert.deepEqual(request.payload, {
      scan_scope_id: "resource-catalog",
      expected_generation: 7,
      selections: [{ entry_id: "entry-a", expected_revision: 2 }],
    });
    return {
      protocol_version: request.protocol_version,
      trace: request.trace,
      command_id: request.command_id,
      outcome: {
        status: "succeeded",
        data: {
          scope: {
            scan_scope_id: "resource-catalog",
            root_display_name: "Resource catalog",
            activated_at_unix_ms: 1,
            generation: 8,
          },
          resources: [],
          removed_entry_ids: ["entry-a"],
          removed_at_unix_ms: 10,
        },
      },
    };
  });
  try {
    const result = await resourceManagerRuntime.removeMissing({
      scan_scope_id: "resource-catalog",
      expected_generation: 7,
      selections: [{ entry_id: "entry-a", expected_revision: 2 }],
    });
    assert.deepEqual(result.removed_entry_ids, ["entry-a"]);
  } finally {
    clearMocks();
    if (previousWindow === undefined) {
      Reflect.deleteProperty(globalThis, "window");
    } else {
      Object.defineProperty(globalThis, "window", {
        value: previousWindow,
        configurable: true,
      });
    }
  }
});

const executionBindingFixture: ResourceIndexExecutionBindingLoadResult = {
  target: {
    target_id: "temporary.direct_index/semantic-index-route-group",
    pipeline_id: "temporary.direct_index",
    route_group_id: "semantic-index-route-group",
    definition_version: 1,
    operation: "chat",
    required_capabilities: [],
  },
  binding: {
    target_id: "temporary.direct_index/semantic-index-route-group",
    intent: {
      kind: "explicit",
      channel_id: "paused-channel",
      model_id: "paused-model",
    },
    revision: 7,
    updated_at_unix_ms: 10,
  },
  route_catalog: {
    schema_version: "1.0",
    catalog_version: "a".repeat(64),
    default_chat_route: {
      channel_id: "ready-channel",
      model_id: "ready-model",
      definition_fingerprint: "b".repeat(64),
    },
    routes: [
      {
        channel_id: "embedding-channel",
        model_id: "embedding-model",
        operation: "embedding",
        definition_fingerprint: "c".repeat(64),
        capabilities: ["web_search"],
        enabled: true,
        invocable: true,
        unavailable_reason: null,
      },
      {
        channel_id: "no-search-channel",
        model_id: "no-search-model",
        operation: "chat",
        definition_fingerprint: "d".repeat(64),
        capabilities: [],
        enabled: true,
        invocable: true,
        unavailable_reason: null,
      },
      {
        channel_id: "paused-channel",
        model_id: "paused-model",
        operation: "chat",
        definition_fingerprint: "e".repeat(64),
        capabilities: ["web_search"],
        enabled: false,
        invocable: false,
        unavailable_reason: "llm.workbench.channel_disabled",
      },
      {
        channel_id: "ready-channel",
        model_id: "ready-model",
        operation: "chat",
        definition_fingerprint: "b".repeat(64),
        capabilities: ["web_search"],
        enabled: true,
        invocable: true,
        unavailable_reason: null,
      },
    ],
  },
};

test("execution binding shows only compatible routes and preserves an unavailable selection", () => {
  assert.deepEqual(
    resourceIndexExecutionRoutes(executionBindingFixture).map((route) => [
      route.channel_id,
      route.model_id,
    ]),
    [
      ["no-search-channel", "no-search-model"],
      ["paused-channel", "paused-model"],
      ["ready-channel", "ready-model"],
    ],
  );

  const html = renderToStaticMarkup(
    <ResourceExecutionBindingPanel
      state={executionBindingFixture}
      draft={executionBindingFixture.binding.intent}
      busy={false}
      onDraftChange={() => undefined}
      onSave={() => undefined}
    />,
  );
  assert.match(html, />索引执行模型</);
  assert.match(html, /paused-channel \/ paused-model（当前不可用）/);
  assert.match(html, />所选模型渠道当前已停用</);
  assert.match(html, /aria-pressed="true"[^>]*>指定模型</);
  assert.doesNotMatch(html, /embedding-channel \/ embedding-model/);
});

test("default binding remains editable while the workbench catalog is unavailable", () => {
  const unavailable = {
    ...executionBindingFixture,
    binding: {
      ...executionBindingFixture.binding,
      intent: { kind: "use_default" as const },
    },
    route_catalog: null,
  };
  const html = renderToStaticMarkup(
    <ResourceExecutionBindingPanel
      state={unavailable}
      draft={unavailable.binding.intent}
      busy={false}
      onDraftChange={() => undefined}
      onSave={() => undefined}
    />,
  );
  assert.match(html, /LLM 工作台目录暂不可用，仍可保存默认模型模式/);
  assert.match(html, /创建索引批次时读取工作台默认模型/);
});

test("execution binding runtime loads and saves only the resource-owned intent", async () => {
  const previousWindow = globalThis.window;
  Object.defineProperty(globalThis, "window", {
    value: globalThis,
    configurable: true,
  });
  mockIPC((command, payload) => {
    const request = (payload as { request: Record<string, unknown> }).request;
    if (command === "resource_manager_execution_binding_load") {
      assert.equal(request.command, "resource.manager_execution_binding_load");
      assert.deepEqual(request.payload, {});
      return {
        protocol_version: request.protocol_version,
        trace: request.trace,
        command_id: request.command_id,
        outcome: { status: "succeeded", data: executionBindingFixture },
      };
    }
    assert.equal(command, "resource_manager_execution_binding_save");
    assert.equal(request.command, "resource.manager_execution_binding_save");
    assert.deepEqual(request.payload, {
      target_id: executionBindingFixture.target.target_id,
      expected_revision: 7,
      intent: { kind: "use_default" },
    });
    return {
      protocol_version: request.protocol_version,
      trace: request.trace,
      command_id: request.command_id,
      outcome: {
        status: "succeeded",
        data: {
          binding: {
            ...executionBindingFixture.binding,
            intent: { kind: "use_default" },
            revision: 8,
          },
        },
      },
    };
  });
  try {
    const loaded = await resourceManagerRuntime.loadExecutionBinding({});
    assert.equal(loaded.binding.revision, 7);
    const saved = await resourceManagerRuntime.saveExecutionBinding({
      target_id: executionBindingFixture.target.target_id,
      expected_revision: 7,
      intent: { kind: "use_default" },
    });
    assert.equal(saved.binding.revision, 8);
  } finally {
    clearMocks();
    if (previousWindow === undefined) {
      Reflect.deleteProperty(globalThis, "window");
    } else {
      Object.defineProperty(globalThis, "window", {
        value: previousWindow,
        configurable: true,
      });
    }
  }
});

test("index scheme editor exposes only supported formats and valid field defaults", () => {
  const first = createResourceIndexCustomField([]);
  const third = createResourceIndexCustomField([
    first,
    { ...first, field_id: "custom_field_2" },
  ]);
  const multi = applyResourceIndexCustomFieldFormat(third, "multi_choice");
  assert.equal(third.field_id, "custom_field_3");
  assert.match(third.explanation, /字段描述的资源信息/);
  assert.match(third.instructions, /填写与资源直接相关/);
  assert.deepEqual(
    {
      format: multi.format,
      min: multi.min_values,
      max: multi.max_values,
      options: multi.options,
    },
    {
      format: "multi_choice",
      min: 1,
      max: 2,
      options: ["选项一", "选项二"],
    },
  );

  const scheme: ResourceIndexScheme = {
    schema_version: 1,
    revision: 3,
    profile_id: "study",
    default_max_output_tokens: 8_192,
    stage1_task_timeout_seconds: 1_200,
    prompt_catalog: {
      schema_id: "yichen.resource_index.prompt_catalog",
      schema_version: 1,
      revision: 1,
      templates: [],
    },
    stage1_direct_prompt_catalog: {
      schema_id: "yichen.resource.stage1_direct.prompt_catalog",
      schema_version: 1,
      revision: 1,
      common_constraints: "受保护公共约束",
      templates: [],
    },
    prompt: "",
    custom_fields: [multi],
    classification_definitions: [
      {
        classification_id: "resource.other",
        display_name: "其他资源",
        explanation: "不属于其他已定义分类的资源。",
      },
    ],
    review_acknowledgements: [],
    system_fields: [
      {
        field_id: "category",
        display_name: "分类",
        producer: "llm",
        available: true,
      },
    ],
    updated_at_unix_ms: 10,
  };
  const html = renderToStaticMarkup(
    <IndexSchemeDialog
      scheme={scheme}
      busy={false}
      onClose={() => undefined}
      onSave={() => undefined}
    />,
  );
  for (const label of [
    "段落",
    "单个词",
    "多个自由词",
    "单选固定词",
    "多选固定词",
  ]) {
    assert.match(html, new RegExp(`>${label}<`));
  }
  assert.match(html, />当前索引方案</);
  assert.match(html, /custom_field_3/);
  assert.match(html, />字段解释</);
  assert.match(html, />填写要求</);
  assert.match(html, /单次模型输出上限（Token）/);
  assert.match(html, /value="8192"/);
  assert.match(html, />保存索引方案</);
});

test("index scheme editor blocks invalid bounds and option counts with clear feedback", () => {
  const base = applyResourceIndexCustomFieldFormat(
    createResourceIndexCustomField([]),
    "multi_choice",
  );
  const boundsErrors = validateResourceIndexCustomFields([
    { ...base, min_values: 3, max_values: 2 },
  ]);
  assert.match(boundsErrors.join("\n"), /最少不能大于最多/);

  const optionErrors = validateResourceIndexCustomFields([
    { ...base, max_values: 3 },
  ]);
  assert.match(optionErrors.join("\n"), /最多数量不能超过固定选项数量/);

  const duplicateErrors = validateResourceIndexCustomFields(
    [base, { ...base }],
    ["category"],
  );
  assert.match(duplicateErrors.join("\n"), /字段 ID 与另一个自定义字段重复/);

  const explanationErrors = validateResourceIndexCustomFields([
    { ...base, explanation: "" },
  ]);
  assert.match(explanationErrors.join("\n"), /字段解释不能为空/);

  const requirementErrors = validateResourceIndexCustomFields([
    { ...base, instructions: "" },
  ]);
  assert.match(requirementErrors.join("\n"), /填写要求不能为空/);

  const invalidScheme: ResourceIndexScheme = {
    schema_version: 1,
    revision: 5,
    profile_id: "quick",
    default_max_output_tokens: 255,
    stage1_task_timeout_seconds: 1_200,
    prompt_catalog: {
      schema_id: "yichen.resource_index.prompt_catalog",
      schema_version: 1,
      revision: 1,
      templates: [],
    },
    stage1_direct_prompt_catalog: {
      schema_id: "yichen.resource.stage1_direct.prompt_catalog",
      schema_version: 1,
      revision: 1,
      common_constraints: "受保护公共约束",
      templates: [],
    },
    prompt: "",
    custom_fields: [{ ...base, max_values: 3 }],
    classification_definitions: [
      {
        classification_id: "resource.other",
        display_name: "其他资源",
        explanation: "不属于其他已定义分类的资源。",
      },
    ],
    review_acknowledgements: [],
    system_fields: [],
    updated_at_unix_ms: 10,
  };
  const html = renderToStaticMarkup(
    <IndexSchemeDialog
      scheme={invalidScheme}
      busy={false}
      onClose={() => undefined}
      onSave={() => undefined}
    />,
  );
  assert.match(html, /role="alert"/);
  assert.match(html, />请先修正索引方案</);
  assert.match(html, /最多数量不能超过固定选项数量/);
  assert.match(html, /请输入允许范围内的整数/);
  assert.match(html, /disabled=""[^>]*>.*保存索引方案/s);
});

test("resource details expose indexed custom fields with safe scalar and list formatting", () => {
  const html = renderToStaticMarkup(
    <ResourceCustomFields
      definitions={[
        {
          field_id: "audience",
          display_name: "适用人群",
          explanation: "资源所适合的使用者群体。",
          instructions: "填写适用人群。",
          format: "term_list",
          min_values: 1,
          max_values: 3,
          options: [],
        },
      ]}
      values={{
        audience: ["初学者", "专业用户"],
        unconfigured: "<script>alert(1)</script>",
        unsupported: { nested: true },
      }}
    />,
  );
  assert.match(html, />自定义字段</);
  assert.match(html, />适用人群</);
  assert.match(html, /初学者、专业用户/);
  assert.match(html, />unconfigured</);
  assert.match(html, /&lt;script&gt;alert\(1\)&lt;\/script&gt;/);
  assert.doesNotMatch(html, /<script>/);
  assert.match(html, /无法显示（格式不受支持）/);
  assert.equal(formatResourceCustomFieldValue(true), "是");
  assert.equal(formatResourceCustomFieldValue([1, false, null]), "1、否、空");
});

test("resource details render every compiled pipeline field without a domain switch", () => {
  const html = renderToStaticMarkup(
    <ResourcePipelineFields
      values={{
        "document.research_overview": {
          display_name: "研究综述",
          producer: "llm",
          status: "known",
          values: ["一段可追溯的长篇综合。"],
          evidence_urls: ["https://example.test/review"],
        },
        "software.compatibility_notes": {
          display_name: "兼容性说明",
          producer: "policy",
          status: "needs_confirmation",
          values: [],
          evidence_urls: [],
        },
        "future.user_field": {
          status: "unknown",
          values: [],
          evidence_urls: [],
        },
        "legacy.scalar_field": "旧格式仍须展示",
        "legacy.list_field": ["条目一", "条目二"],
        "legacy.object_field": { nested: "对象值" },
      }}
    />,
  );

  assert.match(html, />管道索引字段</);
  assert.match(html, />研究综述</);
  assert.match(html, /一段可追溯的长篇综合/);
  assert.match(html, /模型语义/);
  assert.match(html, /https:\/\/example\.test\/review/);
  assert.match(html, />兼容性说明</);
  assert.match(html, /需要人工确认后再写入/);
  assert.match(html, />future\.user_field</);
  assert.match(html, /现有事实或来源不足/);
  assert.match(html, />legacy\.scalar_field</);
  assert.match(html, /旧格式仍须展示/);
  assert.match(html, />legacy\.list_field</);
  assert.match(html, /条目一/);
  assert.match(html, /条目二/);
  assert.match(html, />legacy\.object_field</);
  assert.match(html, /对象值/);
  assert.match(html, /兼容值/);
});

test("artifact-backed pipeline fields point to the artifact section without preloading text", () => {
  const html = renderToStaticMarkup(
    <ResourcePipelineFields
      values={{
        "document.research_overview": {
          display_name: "研究综述",
          producer: "llm",
          status: "known",
          values: [],
          evidence_urls: [],
          artifact_ids: ["artifact-research-overview"],
        },
      }}
    />,
  );

  assert.match(html, /正文已收纳至索引资料，可在下方资料区查看/);
  assert.doesNotMatch(html, /已确认，但该字段没有可显示的值/);
  assert.doesNotMatch(html, /artifact-research-overview/);
});

test("legacy detail slots distinguish unexecuted depth from executed unknown fields", () => {
  assert.equal(
    semanticDepthPlaceholder("creators", [
      {
        "music.display_title": {
          status: "known",
          values: ["Elden Ring"],
          evidence_urls: [],
        },
      },
    ]),
    "当前索引深度未执行",
  );
  assert.equal(
    semanticDepthPlaceholder("creators", [
      {
        "music.creators_and_performers": {
          status: "unknown",
          values: [],
          evidence_urls: [],
        },
      },
    ]),
    "现有事实或来源不足",
  );
  assert.equal(
    semanticDepthPlaceholder("long_summary", [
      {
        "document.research_overview": {
          status: "needs_confirmation",
          values: [],
          evidence_urls: [],
        },
      },
    ]),
    "字段等待人工确认",
  );
});

test("resource item detail exposes an exact item rerun without expanding its group", () => {
  const resource = {
    entry_id: "entry-a",
    credential_revision: 1,
    index_document_revision: 7,
    index_stage: completedFactStage(),
    items: [{ item_id: "item-a" }],
  } as ResourceManagerResourceInfo;
  const html = renderToStaticMarkup(
    <ResourceItemFactRerunAction
      resource={resource}
      item={{ item_id: "item-a", containing_group: "画集" }}
      busy={false}
      onRerun={() => undefined}
    />,
  );

  assert.match(html, />重新索引此项</);
  assert.match(html, /通过所属资源包的标准流程，只重新索引这个资源项/);
  assert.doesNotMatch(html, /disabled=""/);
});

test("resource item rerun fails closed while fact review is pending or unavailable", () => {
  const resource = {
    entry_id: "entry-a",
    index_document_revision: 7,
    index_stage: completedFactStage(),
    items: [{ item_id: "item-a" }],
  } as ResourceManagerResourceInfo;
  const html = renderToStaticMarkup(
    <ResourceItemFactRerunAction
      resource={resource}
      item={{ item_id: "item-a", containing_group: null }}
      busy={false}
      disabledReason="请先完成并保存事实索引资源审查表"
      onRerun={() => undefined}
    />,
  );

  assert.match(html, /disabled=""/);
  assert.match(html, /请先完成并保存事实索引资源审查表/);
});

test("legacy boundary reviews are read-only and route to the full structure table", () => {
  const reviewEntry = {
    review_id: "review-a",
    boundary_relative_path: "画集",
    containing_group: "附加内容",
    source_label: "原画集",
    reason: "分类名称不能直接视为资源项",
  };
  const boundaryUnit = {
    kind: "boundary" as const,
    entry_id: "entry-a",
    unit_id: "unit-boundary-a",
    payload_sha256: "a".repeat(64),
    automatic_payload_sha256: "b".repeat(64),
    package_name: "黑暗之魂",
    completed_at_unix_ms: 10,
    review_entries: [reviewEntry],
    review_draft: {
      decision: {
        resolve_boundaries: [
          {
            review_id: "review-a",
            boundary_relative_path: "画集",
            resolution: "keep_as_item",
          },
        ],
        expand_directories: [],
      },
    },
  } as unknown as ResourceIndexReviewUnitView;
  const sharedProps = {
    stage: "facts" as const,
    units: [boundaryUnit],
    draft: new Map(),
    busy: false,
    error: null,
    notice: null,
    rerunDisabledReason: "结构判断完成后才能重新填写",
    refillActive: false,
    refillCancelling: false,
    onStageChange: () => undefined,
    onBack: () => undefined,
    onView: () => undefined,
    onClassificationDraftChange: () => undefined,
    onFieldDraftChange: () => undefined,
    onOpenStructure: () => undefined,
    onRerun: () => undefined,
    onCancelRefill: () => undefined,
    onSubmitDraft: () => undefined,
  };
  const unresolved = renderToStaticMarkup(
    <ResourceIndexReviewPage {...sharedProps} />,
  );
  assert.match(unresolved, /原画集/);
  assert.match(unresolved, /分类名称不能直接视为资源项/);
  assert.match(unresolved, /旧结构判断，只读/);
  assert.match(unresolved, /旧版结构记录/);
  assert.match(unresolved, />调整结构</);
  assert.match(unresolved, /使用完整资源结构表调整资源项/);
  assert.doesNotMatch(unresolved, />作为资源项|>展开一级|>排除/);
  assert.match(unresolved, /0 个审核单元的草稿可保存/);
  assert.match(unresolved, /查看 原画集 的完整结构判断/);
  assert.match(unresolved, />AI 重新填写本阶段</);

  const refillActive = renderToStaticMarkup(
    <ResourceIndexReviewPage
      {...sharedProps}
      rerunDisabledReason={null}
      refillActive={true}
    />,
  );
  assert.match(refillActive, />取消 AI 填写</);
  assert.match(refillActive, /终止当前 AI 填写并释放模型资源/);

  const unified = renderToStaticMarkup(
    <ResourceIndexReviewPage
      {...sharedProps}
      stage="information"
      units={[]}
      unifiedReviewPage={<div>第二阶段统一审核已连接</div>}
    />,
  );
  assert.match(unified, /第二阶段统一审核已连接/);
  assert.doesNotMatch(unified, /准备中 · 未启用/);
});

test("fact review never reports an unavailable queue as cleared", () => {
  const html = renderToStaticMarkup(
    <ResourceIndexReviewPage
      stage="facts"
      units={[]}
      queueAvailable={false}
      draft={new Map()}
      busy={false}
      error="资源审查队列加载失败"
      notice={null}
      rerunDisabledReason="资源审查队列不可用"
      refillActive={false}
      refillCancelling={false}
      onStageChange={() => undefined}
      onBack={() => undefined}
      onView={() => undefined}
      onClassificationDraftChange={() => undefined}
      onFieldDraftChange={() => undefined}
      onRerun={() => undefined}
      onCancelRefill={() => undefined}
      onSubmitDraft={() => undefined}
    />,
  );

  assert.match(html, /恢复前不会视为审核完成/);
  assert.doesNotMatch(html, /事实索引审查表已清空/);
  assert.match(html, /disabled=""/);
});

test("direct Stage 1 facts stay separate from legacy rows and preserve queue fences", () => {
  const projection = {
    schema_id: "yichen.resource.stage1.review_projection",
    schema_version: 1,
    session_id: "session-direct-a",
    generation: 3,
    source_draft_revision: 4,
    review_atomicity: "per_item_with_group_summary_after_all_complete",
    frozen_schema: {
      scheme_revision: 2,
      classification_catalog_generation: 2,
      field_catalog_sha256: "a".repeat(64),
      classification_catalog_sha256: "b".repeat(64),
      field_contracts: [
        {
          field_id: "fact.release_date",
          display_name: "发行日期",
          explanation: "正式发行日期",
          filling_requirement: "填写可核实日期",
          value_type: "text",
          cardinality: "single",
          minimum_values: 1,
          maximum_values: 1,
          json_object_contract: null,
          scope: "item",
          producer: "llm",
          unknown_policy: "allowed",
          evidence_requirement: "required",
          quality_rules: [],
          activation_profiles: [],
        },
      ],
      classification_definitions: [
        {
          classification_id: "resource.game",
          display_name: "游戏",
          explanation: "电子游戏",
        },
      ],
    },
    units: [
      {
        boundary: {
          candidate_id: "candidate-elden-ring",
          parent_candidate_id: "candidate-package-elden-ring",
          mechanical_label: "Elden Ring",
          containing_group: null,
        },
        fact: {
          target: {
            target_id: "target-elden-ring",
            source_draft_revision: 4,
            target_kind: "item",
            identity_state: "confirmed",
            identity_candidate: { standard_name: "ELDEN RING" },
            identity_verification: "confirmed",
            identity_verification_candidate: null,
            classification_state: "known",
            classification_id: "resource.game",
            classification_verification: "confirmed",
            classification_verification_id: null,
            review_kind: "normal",
          },
          fields: [
            {
              field_id: "fact.release_date",
              research_state: "known",
              candidate_value: "2022-02-25",
              verification_state: "confirmed",
              verified_value: null,
            },
          ],
        },
        review_binding: {
          entry_id: "entry-elden-ring",
          unit_id: "unit-direct-a",
          payload_sha256: "c".repeat(64),
          automatic_payload_sha256: "d".repeat(64),
          operator_revision: 7,
        },
      },
    ],
  };
  const draft = resourceStage1DirectDraftFromReviews([projection] as never);
  const decisions = resourceStage1DirectSaveDecisions(
    [projection] as never,
    draft,
  );
  assert.equal(decisions.length, 1);
  assert.equal(decisions[0]?.entry_id, "entry-elden-ring");
  assert.equal(decisions[0]?.target_id, "target-elden-ring");
  assert.equal(decisions[0]?.decision.operator_revision, 7);
  assert.equal(decisions[0]?.decision.kind, "fact");

  const html = renderToStaticMarkup(
    <ResourceIndexReviewPage
      stage="facts"
      units={[]}
      directReviews={[projection] as never}
      directDraft={draft}
      draft={new Map()}
      busy={false}
      error={null}
      notice={null}
      rerunDisabledReason={null}
      refillActive={false}
      refillCancelling={false}
      onStageChange={() => undefined}
      onBack={() => undefined}
      onView={() => undefined}
      onClassificationDraftChange={() => undefined}
      onFieldDraftChange={() => undefined}
      onRerun={() => undefined}
      onCancelRefill={() => undefined}
      onSubmitDraft={() => undefined}
    />,
  );
  assert.match(html, /class="resource-index-review__sheet"/);
  assert.match(html, /data-stage1-review-entry-id="entry-elden-ring"/);
  assert.match(html, /第一阶段直写/);
  assert.match(html, /发行日期/);
  assert.match(html, /第一阶段直写 1\/1 个具备通过条件/);
  assert.match(html, /aria-label="否决资源包 entry-elden-ring"/);
  assert.match(html, /aria-label="调整资源包 entry-elden-ring 的结构"/);
  assert.doesNotMatch(html, /否决整个资源项|排除整个资源项/);
  assert.doesNotMatch(html, /旧版索引，可继续审核/);

  const directDraftEntry = [...draft.entries()][0];
  assert.ok(directDraftEntry);
  const [directDraftKey, directUnitDraft] = directDraftEntry;
  const releaseDateDraft = directUnitDraft.fields["fact.release_date"];
  assert.ok(releaseDateDraft);
  const fieldRejectedDraft = {
    ...directUnitDraft,
    fields: {
      ...directUnitDraft.fields,
      "fact.release_date": { ...releaseDateDraft, mode: "reject" as const },
    },
  };
  assert.equal(resourceStage1DirectDraftRejectsUnit(fieldRejectedDraft), true);
  const [fieldRejectedDecision] = resourceStage1DirectSaveDecisions(
    [projection] as never,
    new Map([[directDraftKey, fieldRejectedDraft]]),
  );
  assert.equal(fieldRejectedDecision?.decision.kind, "fact");
  if (fieldRejectedDecision?.decision.kind !== "fact") {
    throw new Error("expected fact rejection decision");
  }
  assert.equal(fieldRejectedDecision.decision.identity_decision.kind, "reject");
  assert.equal(
    fieldRejectedDecision.decision.classification_decision.kind,
    "reject",
  );
  assert.ok(
    fieldRejectedDecision.decision.field_decisions.every(
      (field) => field.decision.kind === "reject",
    ),
  );
  assert.equal(
    resourceStage1DirectDecisionIsApprovalReady(fieldRejectedDecision),
    false,
  );
  assert.equal(
    resourceStage1DirectDecisionIsComplete(fieldRejectedDecision),
    false,
  );
  const recoveredDraft = resourceStage1DirectDraftWithUnitRejection(
    fieldRejectedDraft,
    false,
  );
  assert.equal(resourceStage1DirectDraftRejectsUnit(recoveredDraft), false);
  assert.equal(recoveredDraft.fields["fact.release_date"]?.mode, "unresolved");
  assert.equal(
    resourceStage1DirectRejectUnitLabel("package"),
    "排除整个资源包",
  );
  assert.equal(resourceStage1DirectRejectUnitLabel("item"), "排除整个资源项");

  const savedProjection = {
    ...projection,
    units: projection.units.map((unit) => ({
      ...unit,
      saved_decision: {
        kind: "fact" as const,
        confirmed_draft_revision: 4,
        identity_decision: {
          kind: "replace" as const,
          value: { standard_name: "ELDEN RING revised" },
        },
        classification_decision: { kind: "unresolved" as const },
        field_decisions: [
          {
            field_id: "fact.release_date",
            decision: { kind: "not_available" as const },
          },
        ],
        operator_revision: 6,
        reviewed_record_sha256: null,
      },
    })),
  };
  const restoredDraft = resourceStage1DirectDraftFromReviews([
    savedProjection,
  ] as never);
  const restoredDecision = resourceStage1DirectSaveDecisions(
    [savedProjection] as never,
    restoredDraft,
  )[0];
  assert.equal(
    [...restoredDraft.values()][0]?.classification.mode,
    "unresolved",
  );
  assert.equal(
    restoredDecision,
    undefined,
    "a restored unresolved classification remains visible but cannot be submitted",
  );
});

test("direct Stage 1 keeps two failing items inside one healthy package group", () => {
  const packageUnit = {
    boundary: {
      candidate_id: "candidate-package-a",
      parent_candidate_id: null,
      mechanical_label: "小波测试资源包",
      containing_group: null,
    },
    fact: {
      target: {
        target_id: "target-package-a",
        source_draft_revision: 8,
        target_kind: "package",
        identity_state: "confirmed",
        identity_candidate: { standard_name: "小波测试资源包" },
        identity_verification: "confirmed",
        identity_verification_candidate: null,
        classification_state: "known",
        classification_id: "resource.package",
        classification_verification: "confirmed",
        classification_verification_id: null,
        review_kind: "normal",
      },
      fields: [
        {
          field_id: "package.publisher",
          research_state: "known",
          candidate_value: "测试出版方",
          verification_state: "confirmed",
          verified_value: "测试出版方",
        },
      ],
    },
    review_binding: {
      entry_id: "entry-package-a",
      unit_id: "unit-package-a",
      payload_sha256: "1".repeat(64),
      automatic_payload_sha256: "2".repeat(64),
      operator_revision: 3,
    },
  };
  const failingItem = (index: number) => ({
    boundary: {
      candidate_id: `candidate-item-${index}`,
      parent_candidate_id: "candidate-package-a",
      mechanical_label: `待修资源项 ${index}`,
      containing_group: "正文",
    },
    fact: {
      target: {
        target_id: `target-item-${index}`,
        source_draft_revision: 8,
        target_kind: "item",
        identity_state: "confirmed",
        identity_candidate: { standard_name: `待修资源项 ${index}` },
        identity_verification: "confirmed",
        identity_verification_candidate: null,
        classification_state: "known",
        classification_id: "resource.document",
        classification_verification: "confirmed",
        classification_verification_id: null,
        review_kind: "normal",
      },
      fields: [
        {
          field_id: "identity.original_title",
          research_state: "known",
          candidate_value: `待修资源项 ${index}`,
          verification_state: "confirmed",
          verified_value: null,
        },
        {
          field_id: "fact.page_count",
          research_state: "unknown",
          candidate_value: null,
          verification_state: "reject",
          verified_value: null,
        },
      ],
    },
    review_binding: {
      entry_id: "entry-package-a",
      unit_id: `unit-item-${index}`,
      payload_sha256: `${index + 2}`.repeat(64),
      automatic_payload_sha256: `${index + 4}`.repeat(64),
      operator_revision: 3,
    },
  });
  const firstFailingItem = failingItem(1);
  const secondFailingItem = failingItem(2);
  const projection = {
    schema_id: "yichen.resource.stage1.review_projection",
    schema_version: 1,
    session_id: "session-package-a",
    generation: 4,
    source_draft_revision: 8,
    review_atomicity: "per_item_with_group_summary_after_all_complete",
    frozen_schema: {
      scheme_revision: 5,
      classification_catalog_generation: 5,
      field_catalog_sha256: "a".repeat(64),
      classification_catalog_sha256: "b".repeat(64),
      field_contracts: [
        {
          field_id: "identity.original_title",
          display_name: "原名",
          explanation: "原始语言正式名称",
          filling_requirement: "填写可核实原名",
          value_type: "text",
          cardinality: "single",
          minimum_values: 1,
          maximum_values: 1,
          json_object_contract: null,
          scope: "item",
          producer: "llm",
          unknown_policy: "allowed",
          evidence_requirement: "required",
          quality_rules: [],
          activation_profiles: [],
        },
        {
          field_id: "package.publisher",
          display_name: "出版方",
          explanation: "资源包出版方",
          filling_requirement: "填写可核实出版方",
          value_type: "text",
          cardinality: "single",
          minimum_values: 1,
          maximum_values: 1,
          json_object_contract: null,
          scope: "package",
          producer: "llm",
          unknown_policy: "allowed",
          evidence_requirement: "required",
          quality_rules: [],
          activation_profiles: [],
        },
        {
          field_id: "fact.page_count",
          display_name: "页数",
          explanation: "文档页数",
          filling_requirement: "填写可核实页数",
          value_type: "integer",
          cardinality: "single",
          minimum_values: 1,
          maximum_values: 1,
          json_object_contract: null,
          scope: "item",
          producer: "llm",
          unknown_policy: "allowed",
          evidence_requirement: "required",
          quality_rules: [],
          activation_profiles: [],
        },
      ],
      classification_definitions: [
        {
          classification_id: "resource.package",
          display_name: "资源包",
          explanation: "资源包父级",
        },
        {
          classification_id: "resource.document",
          display_name: "文档",
          explanation: "文档资源项",
        },
      ],
    },
    units: [packageUnit, firstFailingItem, secondFailingItem],
  };

  const draft = resourceStage1DirectDraftFromReviews([projection] as never);
  const [packageDraft, firstItemDraft, secondItemDraft] = [...draft.values()];
  assert.ok(packageDraft);
  assert.ok(firstItemDraft);
  assert.ok(secondItemDraft);
  const packageDraftEntry = [...draft.entries()].find(([key]) =>
    key.includes("target-package-a"),
  );
  assert.ok(packageDraftEntry);
  const [packageDraftKey] = packageDraftEntry;
  const unsafePackageDraft = resourceStage1DirectDraftWithUnitRejection(
    packageDraft,
    true,
  );
  const unsafeRecoveryDraft = new Map(draft);
  unsafeRecoveryDraft.set(packageDraftKey, unsafePackageDraft);
  assert.equal(
    resourceStage1DirectSaveDecisions(
      [projection] as never,
      unsafeRecoveryDraft,
    ).some((decision) => decision.target_id === "target-package-a"),
    false,
  );
  const sanitizedRecoveryDraft = resourceStage1DirectDraftFromRecovery(
    [projection] as never,
    [...unsafeRecoveryDraft],
  );
  const sanitizedPackageDraft = sanitizedRecoveryDraft.get(packageDraftKey);
  assert.ok(sanitizedPackageDraft);
  assert.equal(
    resourceStage1DirectDraftRejectsUnit(sanitizedPackageDraft),
    false,
  );
  const packageField = packageUnit.fact.fields[0];
  assert.ok(packageField);
  const partialPackageRejection = {
    ...packageDraft,
    fields: {
      ...packageDraft.fields,
      [packageField.field_id]: {
        ...(packageDraft.fields[packageField.field_id] ?? {
          replacement: "",
        }),
        mode: "reject" as const,
      },
    },
  };
  const partialRecovery = resourceStage1DirectDraftFromRecovery(
    [projection] as never,
    [[packageDraftKey, partialPackageRejection]],
  );
  const sanitizedPartialPackageDraft = partialRecovery.get(packageDraftKey);
  assert.ok(sanitizedPartialPackageDraft);
  assert.equal(
    resourceStage1DirectDraftRejectsUnit(sanitizedPartialPackageDraft),
    false,
  );
  assert.equal(
    resourceStage1DirectUnitIssueCount(packageUnit as never, packageDraft),
    0,
  );
  assert.equal(
    resourceStage1DirectUnitIssueCount(
      firstFailingItem as never,
      firstItemDraft,
    ),
    1,
  );
  assert.equal(
    resourceStage1DirectUnitIssueCount(
      secondFailingItem as never,
      secondItemDraft,
    ),
    1,
  );

  const decisions = resourceStage1DirectSaveDecisions(
    [projection] as never,
    draft,
  );
  assert.equal(decisions.length, 1);
  assert.equal(decisions[0]?.target_id, "target-package-a");
  assert.equal(
    decisions.filter(resourceStage1DirectDecisionIsApprovalReady).length,
    1,
  );
  assert.equal(
    decisions.filter(resourceStage1DirectDecisionIsComplete).length,
    1,
  );

  const html = renderToStaticMarkup(
    <ResourceIndexReviewPage
      stage="facts"
      units={[]}
      directReviews={[projection] as never}
      directDraft={draft}
      resourcePackageNamesByEntryId={
        new Map([["entry-package-a", "目录中的小波测试资源包"]])
      }
      draft={new Map()}
      busy={false}
      error={null}
      notice={null}
      rerunDisabledReason={null}
      refillActive={false}
      refillCancelling={false}
      onStageChange={() => undefined}
      onBack={() => undefined}
      onView={() => undefined}
      onClassificationDraftChange={() => undefined}
      onFieldDraftChange={() => undefined}
      onRerun={() => undefined}
      onCancelRefill={() => undefined}
      onSubmitDraft={() => undefined}
    />,
  );
  assert.equal(
    html.match(/data-stage1-review-entry-id="entry-package-a"/g)?.length,
    2,
  );
  assert.match(html, /目录中的小波测试资源包/);
  assert.match(html, />页数<\/th>/);
  assert.doesNotMatch(html, /data-review-target-kind="package"/);

  const packageAcceptedProjection = {
    ...projection,
    units: [firstFailingItem, secondFailingItem],
  };
  const packageAcceptedDraft = resourceStage1DirectDraftFromReviews([
    packageAcceptedProjection,
  ] as never);
  const packageAcceptedHtml = renderToStaticMarkup(
    <ResourceIndexReviewPage
      stage="facts"
      units={[]}
      directReviews={[packageAcceptedProjection] as never}
      directDraft={packageAcceptedDraft}
      resourcePackageNamesByEntryId={
        new Map([["entry-package-a", "目录中的小波测试资源包"]])
      }
      draft={new Map()}
      busy={false}
      error={null}
      notice={null}
      rerunDisabledReason={null}
      refillActive={false}
      refillCancelling={false}
      onStageChange={() => undefined}
      onBack={() => undefined}
      onView={() => undefined}
      onClassificationDraftChange={() => undefined}
      onFieldDraftChange={() => undefined}
      onRerun={() => undefined}
      onCancelRefill={() => undefined}
      onSubmitDraft={() => undefined}
    />,
  );
  assert.match(packageAcceptedHtml, /目录中的小波测试资源包/);
  assert.equal(
    packageAcceptedHtml.match(/data-stage1-review-entry-id="entry-package-a"/g)
      ?.length,
    2,
  );
  assert.doesNotMatch(packageAcceptedHtml, /data-review-target-kind="package"/);
});

test("direct Stage 1 rejects stale package research choices without publishing package-only legacy facts", () => {
  const packageUnit = {
    boundary: {
      candidate_id: "candidate-package-only",
      parent_candidate_id: null,
      mechanical_label: "小说 测试",
      containing_group: null,
    },
    fact: {
      target: {
        target_id: "target-package-only",
        source_draft_revision: 8,
        target_kind: "package",
        identity_state: "unresolved",
        identity_candidate: null,
        identity_verification: null,
        identity_verification_candidate: null,
        classification_state: "known",
        classification_id: "resource.package",
        classification_verification: null,
        classification_verification_id: null,
        review_kind: "identity_exception",
      },
      fields: [],
    },
    review_binding: {
      entry_id: "entry-package-only",
      unit_id: "unit-package-only",
      payload_sha256: "d".repeat(64),
      automatic_payload_sha256: "e".repeat(64),
      operator_revision: 8,
    },
    saved_decision: {
      kind: "fact",
      confirmed_draft_revision: 8,
      identity_decision: { kind: "use_research" },
      classification_decision: { kind: "use_research" },
      field_decisions: [],
      operator_revision: 7,
      reviewed_record_sha256: null,
    },
  };
  const projection = {
    schema_id: "yichen.resource.stage1.review_projection",
    schema_version: 1,
    session_id: "session-package-only",
    generation: 4,
    source_draft_revision: 8,
    review_atomicity: "per_item_with_group_summary_after_all_complete",
    frozen_schema: {
      scheme_revision: 5,
      classification_catalog_generation: 5,
      field_catalog_sha256: "a".repeat(64),
      classification_catalog_sha256: "b".repeat(64),
      field_contracts: [],
      classification_definitions: [
        {
          classification_id: "resource.package",
          display_name: "资源包",
          explanation: "资源包父级",
        },
      ],
    },
    units: [packageUnit],
  };

  const draft = resourceStage1DirectDraftFromReviews([projection] as never);
  const draftEntry = [...draft.entries()][0];
  assert.ok(draftEntry);
  const [draftKey, packageDraft] = draftEntry;
  assert.equal(packageDraft.identity.mode, "unresolved");
  assert.equal(packageDraft.classification.mode, "use_research");
  assert.equal(
    resourceStage1DirectUnitIssueCount(packageUnit as never, packageDraft),
    1,
  );

  assert.deepEqual(
    resourceStage1DirectSaveDecisions([projection] as never, draft),
    [],
  );

  const staleDraft = new Map(draft);
  staleDraft.set(draftKey, {
    ...packageDraft,
    identity: { ...packageDraft.identity, mode: "use_research" },
  });
  assert.equal(
    resourceStage1DirectSaveDecisions([projection] as never, staleDraft).length,
    0,
  );
  const recovered = resourceStage1DirectDraftFromRecovery(
    [projection] as never,
    [...staleDraft],
  );
  assert.equal(recovered.get(draftKey)?.identity.mode, "unresolved");

  const html = renderToStaticMarkup(
    <ResourceIndexReviewPage
      stage="facts"
      units={[]}
      directReviews={[projection] as never}
      directDraft={draft}
      draft={new Map()}
      busy={false}
      error={null}
      notice={null}
      rerunDisabledReason={null}
      refillActive={false}
      refillCancelling={false}
      onStageChange={() => undefined}
      onBack={() => undefined}
      onView={() => undefined}
      onClassificationDraftChange={() => undefined}
      onFieldDraftChange={() => undefined}
      onRerun={() => undefined}
      onCancelRefill={() => undefined}
      onSubmitDraft={() => undefined}
    />,
  );
  assert.doesNotMatch(html, /resource-index-review__sheet/);
  assert.doesNotMatch(html, /data-stage1-review-entry-id/);
  assert.doesNotMatch(html, /第一阶段直写/);
});

test("direct Stage 1 structure review opens the formal directory confirmation gate", () => {
  const projection = {
    schema_id: "yichen.resource.stage1.structure_review_projection",
    schema_version: 1,
    session_id: "session-structure-a",
    generation: 2,
    source_draft_revision: 5,
    source_fence_sha256: "a".repeat(64),
    frozen_itemization_policy: {},
    candidates: [
      {
        candidate_id: "candidate-game",
        target_kind: "package",
        parent_candidate_id: null,
        mechanical_label: "Elden Ring",
        relation: "standalone",
        containing_group: null,
        source_node_refs: ["node-game"],
        component_refs: [],
        attachment_refs: [],
        excluded_refs: [],
        snapshot_selectors: [],
        boundary_note: null,
      },
    ],
    review_binding: {
      entry_id: "entry-game",
      unit_id: "unit-structure-a",
      payload_sha256: "b".repeat(64),
      automatic_payload_sha256: "c".repeat(64),
      operator_revision: 9,
    },
    proposed_boundary_paths: ["games/elden-ring"],
  };
  const draft = resourceStage1StructureDraftFromReviews([projection] as never);
  const decisions = resourceStage1StructureSaveDecisions(
    [projection] as never,
    draft,
  );
  assert.deepEqual(decisions, []);
  const draftKey = [...draft.keys()][0];
  assert.ok(draftKey);
  const draftItem = draft.get(draftKey);
  assert.ok(draftItem);
  const candidateDraft = draftItem.candidates["candidate-game"];
  assert.ok(candidateDraft);
  const confirmedDraft = new Map(draft);
  confirmedDraft.set(draftKey, {
    ...draftItem,
    candidates: {
      ...draftItem.candidates,
      "candidate-game": { ...candidateDraft, mode: "keep" },
    },
  });
  const [confirmed] = resourceStage1StructureSaveDecisions(
    [projection] as never,
    confirmedDraft,
  );
  assert.equal(confirmed?.target_id, "package-root");
  assert.deepEqual(confirmed?.decision, {
    kind: "structure",
    source_draft_revision: 5,
    structure_decisions: [{ action: "keep", candidate_id: "candidate-game" }],
    operator_revision: 9,
  });

  const html = renderToStaticMarkup(
    <ResourceIndexReviewPage
      stage="facts"
      units={[]}
      structureReviews={[projection] as never}
      structureDraft={draft}
      draft={new Map()}
      busy={false}
      error={null}
      notice={null}
      rerunDisabledReason={null}
      refillActive={false}
      refillCancelling={false}
      onStageChange={() => undefined}
      onBack={() => undefined}
      onView={() => undefined}
      onClassificationDraftChange={() => undefined}
      onFieldDraftChange={() => undefined}
      onRerun={() => undefined}
      onCancelRefill={() => undefined}
      onOpenStructure={() => undefined}
      onSubmitDraft={() => undefined}
    />,
  );
  assert.match(html, /data-review-engine="stage1-direct-structure"/);
  assert.match(html, /资源结构确认/);
  assert.match(html, /1 个目录边界建议/);
  assert.match(html, /Boundary 结果仅作为目录勾选建议/);
  assert.match(html, />打开完整资源结构</);
  assert.match(html, /0 个审核单元的草稿可保存/);
  assert.doesNotMatch(
    html,
    /<select|<textarea|>请选择|>保留资源包|>新增资源项/,
  );

  const replacement = {
    target_kind: "package" as const,
    parent_candidate_ref: null,
    mechanical_label: "ELDEN RING OST",
    relation: "standalone" as const,
    containing_group: null,
    source_node_refs: ["node-game"],
    component_refs: ["audio"],
    attachment_refs: [],
    excluded_refs: [],
    snapshot_selectors: [],
    boundary_note: "原声带",
  };
  const addition = {
    ...replacement,
    target_kind: "item" as const,
    parent_candidate_ref: "candidate-game",
    mechanical_label: "Digital Artbook",
    source_node_refs: ["node-artbook"],
    component_refs: ["artbook"],
    boundary_note: "数字画集",
  };
  const savedProjection = {
    ...projection,
    saved_decision: {
      kind: "structure" as const,
      source_draft_revision: 5,
      structure_decisions: [
        {
          action: "replace" as const,
          candidate_id: "candidate-game",
          candidate_value: replacement,
        },
        {
          action: "add" as const,
          decision_local_key: "addition-artbook",
          candidate_value: addition,
        },
      ],
      operator_revision: 8,
    },
  };
  const restoredDraft = resourceStage1StructureDraftFromReviews([
    savedProjection,
  ] as never);
  const restoredDecision = resourceStage1StructureSaveDecisions(
    [savedProjection] as never,
    restoredDraft,
  )[0];
  assert.deepEqual(restoredDecision?.decision, {
    kind: "structure",
    source_draft_revision: 5,
    structure_decisions: [
      {
        action: "replace",
        candidate_id: "candidate-game",
        candidate_value: { ...replacement, boundary_state: "ready" },
      },
      {
        action: "add",
        decision_local_key: "addition-artbook",
        candidate_value: { ...addition, boundary_state: "ready" },
      },
    ],
    operator_revision: 9,
  });
});

test("direct Stage 1 structure review rejects incomplete additions and duplicate local keys", () => {
  const projection = {
    session_id: "session-structure-validation",
    generation: 1,
    source_draft_revision: 1,
    candidates: [
      {
        candidate_id: "candidate-package",
        target_kind: "package",
        parent_candidate_id: null,
        mechanical_label: "Package",
        relation: "standalone",
        containing_group: null,
        source_node_refs: ["node-package"],
        component_refs: [],
        attachment_refs: [],
        excluded_refs: [],
        snapshot_selectors: [],
        boundary_state: "needs_review",
        boundary_note: "Confirm package split",
      },
    ],
    review_binding: {
      entry_id: "entry-package",
      unit_id: "unit-structure-validation",
      payload_sha256: "a".repeat(64),
      operator_revision: 1,
    },
  };
  const hydrated = resourceStage1StructureDraftFromReviews([
    projection,
  ] as never);
  const draftKey = [...hydrated.keys()][0];
  assert.ok(draftKey);
  const draft = hydrated.get(draftKey);
  assert.ok(draft);
  const packageDraft = draft.candidates["candidate-package"];
  assert.ok(packageDraft);
  const unresolvedKept = {
    ...draft,
    candidates: {
      ...draft.candidates,
      "candidate-package": { ...packageDraft, mode: "keep" as const },
    },
  };
  assert.deepEqual(
    resourceStage1StructureSaveDecisions(
      [projection] as never,
      new Map([[draftKey, unresolvedKept]]) as never,
    ),
    [],
  );
  const decided = {
    ...draft,
    candidates: {
      ...draft.candidates,
      "candidate-package": {
        ...packageDraft,
        mode: "replace" as const,
        replacement: JSON.stringify({
          target_kind: "package",
          parent_candidate_ref: null,
          mechanical_label: "Package",
          relation: "standalone",
          containing_group: null,
          source_node_refs: ["node-package"],
          component_refs: [],
          attachment_refs: [],
          excluded_refs: [],
          snapshot_selectors: [],
          boundary_state: "ready",
          boundary_note: null,
        }),
      },
    },
  };
  const item = {
    target_kind: "item" as const,
    parent_candidate_ref: "candidate-package",
    mechanical_label: "Part one",
    relation: "primary" as const,
    containing_group: null,
    source_node_refs: ["node-part-one"],
    component_refs: [],
    attachment_refs: [],
    excluded_refs: [],
    snapshot_selectors: [],
    boundary_state: "ready" as const,
    boundary_note: null,
  };
  const withAdditions = (additions: readonly unknown[]) =>
    new Map([[draftKey, { ...decided, additions }]]) as never;

  assert.deepEqual(
    resourceStage1StructureSaveDecisions(
      [projection] as never,
      withAdditions([
        {
          decisionLocalKey: "manual-add-1",
          value: JSON.stringify({ ...item, source_node_refs: [] }),
        },
      ]),
    ),
    [],
  );
  assert.deepEqual(
    resourceStage1StructureSaveDecisions(
      [projection] as never,
      withAdditions([
        {
          decisionLocalKey: "manual-add-1",
          value: JSON.stringify({
            ...item,
            boundary_state: "needs_review",
            boundary_note: "Confirm item split",
          }),
        },
      ]),
    ),
    [],
  );
  assert.deepEqual(
    resourceStage1StructureSaveDecisions(
      [projection] as never,
      withAdditions([
        {
          decisionLocalKey: "manual-add-1",
          value: JSON.stringify(item),
        },
        {
          decisionLocalKey: "manual-add-1",
          value: JSON.stringify({
            ...item,
            mechanical_label: "Part two",
            source_node_refs: ["node-part-two"],
          }),
        },
      ]),
    ),
    [],
  );
  assert.deepEqual(
    resourceStage1StructureSaveDecisions(
      [projection] as never,
      new Map([
        [
          draftKey,
          {
            ...decided,
            candidates: {
              ...decided.candidates,
              "candidate-package": {
                ...packageDraft,
                mode: "exclude" as const,
              },
            },
            additions: [
              {
                decisionLocalKey: "manual-add-1",
                value: JSON.stringify(item),
              },
            ],
          },
        ],
      ]) as never,
    ),
    [],
  );
  assert.deepEqual(
    resourceStage1StructureSaveDecisions(
      [projection] as never,
      withAdditions([
        {
          decisionLocalKey: "manual-add-package",
          value: JSON.stringify({
            ...item,
            target_kind: "package",
            parent_candidate_ref: null,
            relation: "standalone",
          }),
        },
      ]),
    ),
    [],
  );
  assert.deepEqual(
    resourceStage1StructureSaveDecisions(
      [projection] as never,
      withAdditions([
        {
          decisionLocalKey: "manual-add-orphan",
          value: JSON.stringify({
            ...item,
            parent_candidate_ref: "missing-package",
          }),
        },
      ]),
    ),
    [],
  );
  assert.equal(
    resourceStage1StructureSaveDecisions(
      [projection] as never,
      withAdditions([
        {
          decisionLocalKey: "manual-add-1",
          value: JSON.stringify(item),
        },
        {
          decisionLocalKey: "manual-add-2",
          value: JSON.stringify({
            ...item,
            mechanical_label: "Part two",
            source_node_refs: ["node-part-two"],
          }),
        },
      ]),
    ).length,
    1,
  );
  assert.equal(
    resourceStage1NextAdditionKey([
      { decisionLocalKey: "manual-add-2" },
      { decisionLocalKey: "custom-key" },
    ]),
    "manual-add-3",
  );
});

test("direct Stage 1 structure drafts persist explicit subsets and rebuild on the returned fence", () => {
  const projection = {
    session_id: "session-structure-draft",
    generation: 1,
    source_draft_revision: 3,
    candidates: [
      {
        candidate_id: "candidate-package",
        target_kind: "package",
        parent_candidate_id: null,
        mechanical_label: "Package",
        relation: "standalone",
        containing_group: null,
        source_node_refs: ["node-package"],
        component_refs: [],
        attachment_refs: [],
        excluded_refs: [],
        snapshot_selectors: [],
        boundary_state: "ready",
        boundary_note: null,
      },
      {
        candidate_id: "candidate-existing-item",
        target_kind: "item",
        parent_candidate_id: "candidate-package",
        mechanical_label: "Existing item",
        relation: "primary",
        containing_group: null,
        source_node_refs: ["node-existing-item"],
        component_refs: [],
        attachment_refs: [],
        excluded_refs: [],
        snapshot_selectors: [],
        boundary_state: "ready",
        boundary_note: null,
      },
    ],
    review_binding: {
      entry_id: "entry-structure-draft",
      unit_id: "unit-structure-draft",
      payload_sha256: "a".repeat(64),
      operator_revision: 4,
    },
  };
  const hydrated = resourceStage1StructureDraftFromReviews([
    projection,
  ] as never);
  const draftKey = [...hydrated.keys()][0];
  assert.ok(draftKey);
  const draft = hydrated.get(draftKey);
  assert.ok(draft);
  const packageDraft = draft.candidates["candidate-package"];
  assert.ok(packageDraft);
  const partialDraft = new Map([
    [
      draftKey,
      {
        ...draft,
        candidates: {
          ...draft.candidates,
          "candidate-package": { ...packageDraft, mode: "keep" as const },
        },
        additions: [
          {
            decisionLocalKey: "manual-add-1",
            value: JSON.stringify({
              target_kind: "item",
              parent_candidate_ref: "candidate-package",
              mechanical_label: "Added item",
              relation: "primary",
              containing_group: null,
              source_node_refs: ["node-added-item"],
              component_refs: [],
              attachment_refs: [],
              excluded_refs: [],
              snapshot_selectors: [],
              boundary_state: "ready",
              boundary_note: null,
            }),
          },
        ],
      },
    ],
  ]);
  const [partialDecision] = resourceStage1StructureDraftSaveDecisions(
    [projection] as never,
    partialDraft as never,
  );
  assert.deepEqual(
    partialDecision?.decision.kind === "structure"
      ? partialDecision.decision.structure_decisions.map(
          (decision) => decision.action,
        )
      : null,
    ["keep", "add"],
  );
  assert.deepEqual(
    resourceStage1StructureSaveDecisions(
      [projection] as never,
      partialDraft as never,
    ),
    [],
  );

  const returnedProjection = {
    ...projection,
    review_binding: {
      ...projection.review_binding,
      payload_sha256: "b".repeat(64),
      operator_revision: 5,
    },
    saved_decision: partialDecision?.decision,
  };
  const restored = resourceStage1StructureDraftFromReviews([
    returnedProjection,
  ] as never);
  const restoredItem = restored.get(draftKey);
  assert.ok(restoredItem);
  assert.equal(restoredItem.candidates["candidate-package"]?.mode, "keep");
  assert.equal(
    restoredItem.candidates["candidate-existing-item"]?.mode,
    "undecided",
  );
  assert.equal(restoredItem.additions[0]?.decisionLocalKey, "manual-add-1");
  const existingItemDraft = restoredItem.candidates["candidate-existing-item"];
  assert.ok(existingItemDraft);
  const completed = new Map(restored);
  completed.set(draftKey, {
    ...restoredItem,
    candidates: {
      ...restoredItem.candidates,
      "candidate-existing-item": {
        ...existingItemDraft,
        mode: "exclude",
      },
    },
  });
  const [finalDecision] = resourceStage1StructureSaveDecisions(
    [returnedProjection] as never,
    completed,
  );
  assert.equal(finalDecision?.payload_sha256, "b".repeat(64));
  assert.equal(
    finalDecision?.decision.kind === "structure"
      ? finalDecision.decision.operator_revision
      : null,
    5,
  );
});

test("fact review offers only the classification schema frozen with its task", () => {
  const stage = completedFactStage();
  const snapshot = stage.fact_snapshot;
  assert.notEqual(snapshot, null);
  if (snapshot === null) throw new Error("expected fact snapshot");
  const classification = snapshot.classifications[0];
  assert.ok(classification);
  snapshot.classifications[0] = {
    ...classification,
    generated: {
      ...classification.generated,
      classification_id: "resource.frozen",
    },
  };
  snapshot.required_facts = [
    {
      item_id: "item-a",
      field_id: "fact.official_original_names",
    },
  ];
  const generatedName = snapshot.generated_values[0];
  assert.ok(generatedName);
  snapshot.generated_values[0] = {
    ...generatedName,
    value: {
      ...generatedName.value,
      field_id: "fact.official_original_names",
      values: ["DARK SOULS"],
    },
  };
  const unit = {
    kind: "fact",
    entry_id: "entry-a",
    unit_id: "unit-fact-a",
    payload_sha256: "d".repeat(64),
    automatic_payload_sha256: "e".repeat(64),
    package_name: "黑暗之魂",
    completed_at_unix_ms: 20,
    review_unit: {
      unit_id: "unit-fact-a",
      item_ids: ["item-a"],
      containing_group: null,
      internal_group_key: "item-a",
      unit_fact_sha256: "f".repeat(64),
      source_fingerprint_sha256: snapshot.source_fingerprint_sha256,
      fact_generation: snapshot.generation,
      origin_run_id: "run-a",
      completed_at_unix_ms: 20,
      status: "pending",
      reviewed_at_unix_ms: null,
    },
    items: [
      {
        item_id: "item-a",
        source_labels: ["DARK SOULS.zip"],
        boundary_kind: "single_file",
        containing_group: null,
        indexing_note: "",
        source_refs: [
          { relative_ref: "DARK SOULS.zip", role: "resource_boundary" },
        ],
        script_facts: {
          total_size_bytes: 1_024,
          modified_at_unix_ms: 20,
          inspected_at_unix_ms: 20,
          detected_formats: ["zip"],
          facets: [],
          completeness: "complete",
        },
        llm_semantics: {
          names: {
            origin_regions: ["日本"],
            official_original_names: ["DARK SOULS"],
            chinese_names: ["黑暗之魂"],
            english_names: ["DARK SOULS"],
            aliases: [],
            edition_and_version_labels: [],
          },
          name: null,
          aliases: [],
        },
      },
    ],
    fact_snapshot: { ...snapshot, requires_review: true },
    frozen_schema: {
      field_contracts: [
        {
          field_id: "fact.official_original_names",
          display_name: "标准名称",
          explanation: "本任务冻结的标准名称字段",
          filling_requirement: "填写标准名称",
          value_type: "text",
          cardinality: "multiple",
          minimum_values: 1,
          maximum_values: 1,
          scope: "item",
          unknown_policy: "allowed",
          options: [],
        },
      ],
      classification_options: [
        {
          classification_id: "resource.frozen",
          display_name: "任务冻结分类",
          explanation: "本任务创建时冻结",
          pipeline_id: "resource.frozen.pipeline",
          pipeline_version: 1,
        },
      ],
    },
  } as unknown as Extract<ResourceIndexReviewUnitView, { kind: "fact" }>;
  const reviewDraft = new Map([
    [
      resourceReviewDraftKey("entry-a", "item-a", "unit-fact-a"),
      {
        unitId: "unit-fact-a",
        entryId: "entry-a",
        itemId: "item-a",
        fieldDrafts: {
          "fact.official_original_names": {
            status: "known" as const,
            value: "人工修正名称\nDARK SOULS",
          },
        },
        classificationTouched: false,
        classificationId: null,
      },
    ],
  ]);
  const callbacks = {
    onStageChange: () => undefined,
    onBack: () => undefined,
    onView: () => undefined,
    onClassificationDraftChange: () => undefined,
    onFieldDraftChange: () => undefined,
    onRerun: () => undefined,
    onCancelRefill: () => undefined,
    onSubmitDraft: () => undefined,
  };
  const html = renderToStaticMarkup(
    <ResourceIndexReviewPage
      {...callbacks}
      stage="facts"
      units={[unit]}
      draft={reviewDraft}
      busy={false}
      error={null}
      notice={null}
      rerunDisabledReason={null}
      refillActive={false}
      refillCancelling={false}
    />,
  );
  assert.match(html, /任务冻结分类/);
  assert.doesNotMatch(html, />本轮事实</);
  assert.match(html, /resource-index-review__record-list/);
  assert.doesNotMatch(html, /resource-index-review__table/);
  assert.match(html, /标准名称/);
  assert.match(html, /人工修正名称\nDARK SOULS/);
  assert.match(html, /编辑 标准名称/);
  assert.match(html, /resource-index-review__field-cell--value-only/);
  assert.doesNotMatch(html, /设置 标准名称 的审查状态/);
  assert.match(html, /每行一个值/);
  assert.match(html, /国家\/地区/);
  assert.match(html, /作者\/主体/);
  assert.match(html, /译名\/别名/);
  assert.match(html, /发行日期/);
  assert.doesNotMatch(html, /核心来源属性/);
  assert.doesNotMatch(html, /DARK SOULS\.zip/);
  assert.doesNotMatch(html, /游戏本体\/DARK SOULS\.zip/);
  assert.match(html, /完整字段、来源与证据/);
  assert.match(html, /title="资源包根目录"/);
  assert.doesNotMatch(html, /分类不是最新版/);
  assert.doesNotMatch(html, /当前设置分类/);

  const pendingReviewDraft = new Map([
    [
      resourceReviewDraftKey("entry-a", "item-a", "unit-fact-a"),
      {
        unitId: "unit-fact-a",
        entryId: "entry-a",
        itemId: "item-a",
        fieldDrafts: {
          "fact.official_original_names": {
            status: "known" as const,
            value: "",
          },
        },
        classificationTouched: false,
        classificationId: null,
      },
    ],
  ]);
  const pendingHtml = renderToStaticMarkup(
    <ResourceIndexReviewPage
      {...callbacks}
      stage="facts"
      units={[unit]}
      draft={pendingReviewDraft}
      busy={false}
      error={null}
      notice={null}
      rerunDisabledReason={null}
      refillActive={false}
      refillCancelling={false}
    />,
  );
  assert.match(pendingHtml, /设置 标准名称 的审查状态/);
});

test("pending review decisions confirm black fact units and retain incomplete red units", () => {
  const stage = completedFactStage();
  const snapshot = stage.fact_snapshot;
  assert.notEqual(snapshot, null);
  if (snapshot === null) throw new Error("expected fact snapshot");
  const unit = {
    kind: "fact",
    entry_id: "entry-a",
    unit_id: "unit-fact-a",
    payload_sha256: "d".repeat(64),
    package_name: "黑暗之魂",
    completed_at_unix_ms: 20,
    review_unit: {
      unit_id: "unit-fact-a",
      item_ids: ["item-a"],
      containing_group: null,
      internal_group_key: "item-a",
      unit_fact_sha256: "e".repeat(64),
      source_fingerprint_sha256: snapshot.source_fingerprint_sha256,
      fact_generation: snapshot.generation,
      origin_run_id: "run-a",
      completed_at_unix_ms: 20,
      status: "pending",
      reviewed_at_unix_ms: null,
    },
    items: [{ item_id: "item-a" }],
    fact_snapshot: { ...snapshot, requires_review: true },
  } as unknown as ResourceIndexReviewUnitView;

  const confirmed = resourceIndexReviewSaveDecisions([unit], new Map());
  assert.equal(confirmed.length, 1);
  assert.deepEqual(confirmed[0]?.decision, {
    kind: "fact",
    payload: {
      structure_action: null,
      field_overrides: [],
      classification_overrides: [],
      item_instruction_updates: [],
    },
  });

  const redUnit = {
    ...unit,
    fact_snapshot: {
      ...snapshot,
      requires_review: true,
      generated_values: snapshot.generated_values.map((fact) => ({
        ...fact,
        value: {
          ...fact.value,
          status: "unknown" as const,
          values: [],
        },
      })),
    },
  } as ResourceIndexReviewUnitView;
  assert.deepEqual(resourceIndexReviewSaveDecisions([redUnit], new Map()), []);

  const filled = new Map([
    [
      JSON.stringify(["entry-a", "unit-fact-a", "item-a"]),
      {
        unitId: "unit-fact-a",
        entryId: "entry-a",
        itemId: "item-a",
        fieldDrafts: {
          "item.title": { status: "known" as const, value: "DARK SOULS" },
        },
        classificationTouched: false,
        classificationId: null,
        indexingNoteTouched: true,
        indexingNote: "优先核对日文原名",
      },
    ],
  ]);
  const corrected = resourceIndexReviewSaveDecisions([redUnit], filled);
  assert.equal(corrected.length, 1);
  assert.equal(
    corrected[0]?.decision.kind === "fact"
      ? corrected[0].decision.payload.field_overrides.length
      : 0,
    1,
  );
  assert.deepEqual(
    corrected[0]?.decision.kind === "fact"
      ? corrected[0].decision.payload.item_instruction_updates
      : [],
    [{ item_id: "item-a", indexing_note: "优先核对日文原名" }],
  );

  const citedUnit = {
    ...unit,
    fact_snapshot: {
      ...snapshot,
      generated_values: snapshot.generated_values.map((fact) => ({
        ...fact,
        value: {
          ...fact.value,
          evidence_urls: ["https://stale.example/automatic-title"],
        },
      })),
    },
  } as ResourceIndexReviewUnitView;
  for (const [decision] of [
    resourceIndexReviewDraftSaveDecisions([citedUnit], filled),
    resourceIndexReviewSaveDecisions([citedUnit], filled),
  ]) {
    assert.equal(decision?.decision.kind, "fact");
    if (decision?.decision.kind !== "fact") {
      throw new Error("expected fact decision");
    }
    const patch = decision.decision.payload.field_overrides[0];
    assert.deepEqual(patch?.replacement?.evidence_urls, []);
    assert.deepEqual(patch?.provenance.source_urls, []);
  }
});

test("draft and final review decisions share the contract order", () => {
  const stage = completedFactStage();
  const snapshot = stage.fact_snapshot;
  assert.notEqual(snapshot, null);
  if (snapshot === null) throw new Error("expected fact snapshot");
  const makeUnit = (entryId: string, unitId: string, completedAt: number) =>
    ({
      kind: "fact",
      entry_id: entryId,
      unit_id: unitId,
      payload_sha256: (entryId === "entry-a" ? "a" : "b").repeat(64),
      package_name: entryId,
      completed_at_unix_ms: completedAt,
      review_unit: {
        unit_id: unitId,
        item_ids: ["item-a"],
        containing_group: null,
        internal_group_key: "item-a",
        unit_fact_sha256: "c".repeat(64),
        source_fingerprint_sha256: snapshot.source_fingerprint_sha256,
        fact_generation: snapshot.generation,
        origin_run_id: `run-${entryId}`,
        completed_at_unix_ms: completedAt,
        status: "pending",
        reviewed_at_unix_ms: null,
      },
      items: [{ item_id: "item-a" }],
      fact_snapshot: { ...snapshot, requires_review: true },
    }) as unknown as Extract<ResourceIndexReviewUnitView, { kind: "fact" }>;
  const units = [
    makeUnit("entry-z", "unit-z", 1),
    makeUnit("entry-a", "unit-a", 2),
  ];
  const draftOrder = resourceIndexReviewDraftSaveDecisions(
    units,
    new Map(),
  ).map((decision) => `${decision.entry_id}/${decision.unit_id}`);
  const finalOrder = resourceIndexReviewSaveDecisions(units, new Map()).map(
    (decision) => `${decision.entry_id}/${decision.unit_id}`,
  );
  assert.deepEqual(draftOrder, ["entry-a/unit-a", "entry-z/unit-z"]);
  assert.deepEqual(finalOrder, ["entry-a/unit-a", "entry-z/unit-z"]);
});

test("fact draft saves never convert ordinary edits into a legacy local discard", () => {
  const stage = completedFactStage();
  const snapshot = stage.fact_snapshot;
  assert.notEqual(snapshot, null);
  if (snapshot === null) throw new Error("expected fact snapshot");
  const unit = {
    kind: "fact",
    entry_id: "entry-a",
    unit_id: "unit-fact-a",
    payload_sha256: "d".repeat(64),
    package_name: "黑暗之魂",
    completed_at_unix_ms: 20,
    review_unit: {
      unit_id: "unit-fact-a",
      item_ids: ["item-a"],
      containing_group: null,
      internal_group_key: "item-a",
      unit_fact_sha256: "e".repeat(64),
      source_fingerprint_sha256: snapshot.source_fingerprint_sha256,
      fact_generation: snapshot.generation,
      origin_run_id: "run-a",
      completed_at_unix_ms: 20,
      status: "pending",
      reviewed_at_unix_ms: null,
    },
    items: [{ item_id: "item-a" }],
    fact_snapshot: { ...snapshot, requires_review: true },
  } as unknown as Extract<ResourceIndexReviewUnitView, { kind: "fact" }>;

  const preservedDraft = new Map([
    [
      JSON.stringify(["entry-a", "unit-fact-a", "item-a"]),
      {
        unitId: "unit-fact-a",
        entryId: "entry-a",
        itemId: "item-a",
        fieldDrafts: {
          "item.title": { status: "known" as const, value: "DARK SOULS" },
        },
        classificationTouched: true,
        classificationId: "resource.game",
        indexingNoteTouched: true,
        indexingNote: "保留的人工提示",
      },
    ],
  ]);
  const [savedDraft] = resourceIndexReviewDraftSaveDecisions(
    [unit],
    preservedDraft,
  );
  assert.equal(savedDraft?.decision.kind, "fact");
  if (savedDraft?.decision.kind !== "fact") {
    throw new Error("expected a fact draft decision");
  }
  assert.equal(savedDraft.decision.payload.structure_action, null);
  assert.equal(
    savedDraft.decision.payload.field_overrides[0]?.replacement?.values[0],
    "DARK SOULS",
  );
  assert.equal(
    savedDraft.decision.payload.classification_overrides[0]?.replacement
      ?.classification_id,
    "resource.game",
  );
  assert.deepEqual(savedDraft.decision.payload.item_instruction_updates, [
    { item_id: "item-a", indexing_note: "保留的人工提示" },
  ]);
  assert.equal(
    preservedDraft.get(JSON.stringify(["entry-a", "unit-fact-a", "item-a"]))
      ?.fieldDrafts["item.title"]?.value,
    "DARK SOULS",
  );
});

test("durable review drafts hydrate manual values, tombstones, and item instructions", () => {
  const stage = completedFactStage();
  const snapshot = stage.fact_snapshot;
  assert.notEqual(snapshot, null);
  if (snapshot === null) throw new Error("expected fact snapshot");
  const provenance = snapshot.generated_values[0]?.provenance;
  assert.ok(provenance);
  const unit = {
    kind: "fact",
    entry_id: "entry-a",
    unit_id: "unit-fact-a",
    payload_sha256: "d".repeat(64),
    automatic_payload_sha256: "e".repeat(64),
    package_name: "黑暗之魂",
    completed_at_unix_ms: 20,
    review_unit: {
      unit_id: "unit-fact-a",
      item_ids: ["item-a"],
      containing_group: null,
      internal_group_key: "item-a",
      unit_fact_sha256: "f".repeat(64),
      source_fingerprint_sha256: snapshot.source_fingerprint_sha256,
      fact_generation: snapshot.generation,
      origin_run_id: "run-a",
      completed_at_unix_ms: 20,
      status: "pending",
      reviewed_at_unix_ms: null,
    },
    items: [{ item_id: "item-a" }],
    fact_snapshot: { ...snapshot, requires_review: true },
    review_draft: {
      entry_id: "entry-a",
      unit_id: "unit-fact-a",
      base_automatic_payload_sha256: "e".repeat(64),
      item_ids: ["item-a"],
      decision: {
        structure_action: null,
        field_overrides: [
          {
            item_id: "item-a",
            field_id: "item.title",
            replacement: {
              field_id: "item.title",
              status: "known",
              values: ["DARK SOULS"],
              evidence_urls: ["https://example.test/title"],
            },
            provenance: {
              ...provenance,
              kind: "human_override",
              producer_id: "resource.manager.ui",
              run_id: null,
              model_ref: null,
            },
          },
        ],
        classification_overrides: [],
        item_instruction_updates: [
          {
            item_id: "item-a",
            indexing_note: "优先核对日文原名",
          },
        ],
      },
      cleared_field_keys: [{ item_id: "item-a", field_id: "item.aliases" }],
      cleared_classification_item_ids: ["item-a"],
      updated_at_unix_ms: 30,
    },
  } as unknown as Extract<ResourceIndexReviewUnitView, { kind: "fact" }>;

  const hydrated = resourceIndexReviewDraftFromUnits([unit]);
  const item = hydrated.get(
    JSON.stringify(["entry-a", "unit-fact-a", "item-a"]),
  );
  assert.equal(item?.fieldDrafts["item.title"]?.value, "DARK SOULS");
  assert.deepEqual(item?.fieldDrafts["item.aliases"], {
    status: "known",
    value: "",
  });
  assert.equal(item?.classificationTouched, true);
  assert.equal(item?.classificationId, null);
  assert.equal(item?.indexingNoteTouched, true);
  assert.equal(item?.indexingNote, "优先核对日文原名");

  const [saved] = resourceIndexReviewDraftSaveDecisions([unit], hydrated);
  assert.equal(saved?.payload_sha256, unit.payload_sha256);
  assert.equal(saved?.decision.kind, "fact");
  if (saved?.decision.kind !== "fact") {
    throw new Error("expected fact draft save decision");
  }
  assert.equal(
    saved.decision.payload.field_overrides.find(
      (field) => field.field_id === "item.aliases",
    )?.replacement,
    null,
  );
  assert.deepEqual(
    saved.decision.payload.classification_overrides.map((classification) => [
      classification.item_id,
      classification.replacement,
    ]),
    [["item-a", null]],
  );
  assert.deepEqual(saved.decision.payload.item_instruction_updates, [
    { item_id: "item-a", indexing_note: "优先核对日文原名" },
  ]);
});

test("package review acknowledgement is saved independently and hides only its completed row", () => {
  const stage = completedFactStage();
  const snapshot = stage.fact_snapshot;
  assert.notEqual(snapshot, null);
  if (snapshot === null) throw new Error("expected fact snapshot");
  const generated = snapshot.generated_values[0];
  assert.ok(generated);
  const unit = {
    kind: "fact",
    entry_id: "entry-a",
    unit_id: "unit-fact-a",
    payload_sha256: "d".repeat(64),
    automatic_payload_sha256: "e".repeat(64),
    package_name: "黑暗之魂",
    completed_at_unix_ms: 20,
    review_unit: {
      unit_id: "unit-fact-a",
      item_ids: ["item-a"],
      containing_group: null,
      internal_group_key: "item-a",
      unit_fact_sha256: "f".repeat(64),
      source_fingerprint_sha256: snapshot.source_fingerprint_sha256,
      fact_generation: snapshot.generation,
      origin_run_id: "run-a",
      completed_at_unix_ms: 20,
      status: "pending",
      reviewed_at_unix_ms: null,
    },
    items: [
      {
        item_id: "item-a",
        source_labels: ["DARK SOULS.zip"],
        boundary_kind: "single_file",
        containing_group: null,
        indexing_note: "",
        source_refs: [
          { relative_ref: "DARK SOULS.zip", role: "resource_boundary" },
        ],
        script_facts: {
          total_size_bytes: 1_024,
          modified_at_unix_ms: 20,
          inspected_at_unix_ms: 20,
          detected_formats: ["zip"],
          facets: [],
          completeness: "complete",
        },
        llm_semantics: {
          names: {
            origin_regions: ["日本"],
            official_original_names: ["DARK SOULS"],
            chinese_names: ["黑暗之魂"],
            english_names: ["DARK SOULS"],
            aliases: [],
            edition_and_version_labels: [],
          },
          name: null,
          aliases: [],
        },
      },
    ],
    fact_snapshot: {
      ...snapshot,
      requires_review: true,
      required_facts: [
        ...snapshot.required_facts,
        { item_id: null, field_id: "package.publisher" },
      ],
      generated_values: [
        {
          ...generated,
          value: {
            ...generated.value,
            status: "needs_confirmation",
          },
        },
        {
          ...generated,
          item_id: null,
          value: {
            ...generated.value,
            field_id: "package.publisher",
            values: ["FromSoftware"],
          },
        },
      ],
    },
  } as unknown as Extract<ResourceIndexReviewUnitView, { kind: "fact" }>;

  const [draftDecision] = resourceIndexReviewDraftSaveDecisions(
    [unit],
    new Map(),
  );
  assert.equal(draftDecision?.decision.kind, "fact");
  if (draftDecision?.decision.kind !== "fact") {
    throw new Error("expected fact draft decision");
  }
  assert.deepEqual(draftDecision.decision.payload.review_acknowledgements, {
    confirmed_standalone_item_ids: [],
    package_facts_confirmed: true,
  });
  const persistedUnit = {
    ...unit,
    review_draft: {
      entry_id: unit.entry_id,
      unit_id: unit.unit_id,
      base_automatic_payload_sha256: unit.automatic_payload_sha256,
      item_ids: unit.review_unit.item_ids,
      decision: {
        ...draftDecision.decision.payload,
        review_acknowledgements: null,
      },
      cleared_field_keys: [],
      cleared_classification_item_ids: [],
      review_acknowledgements:
        draftDecision.decision.payload.review_acknowledgements,
      updated_at_unix_ms: 30,
    },
  } satisfies ResourceIndexReviewUnitView;
  const html = renderToStaticMarkup(
    <ResourceIndexReviewPage
      stage="facts"
      units={[persistedUnit]}
      draft={resourceIndexReviewDraftFromUnits([persistedUnit])}
      busy={false}
      error={null}
      notice={null}
      rerunDisabledReason={null}
      refillActive={false}
      refillCancelling={false}
      onStageChange={() => undefined}
      onBack={() => undefined}
      onView={() => undefined}
      onClassificationDraftChange={() => undefined}
      onFieldDraftChange={() => undefined}
      onRerun={() => undefined}
      onCancelRefill={() => undefined}
      onSubmitDraft={() => undefined}
    />,
  );
  assert.doesNotMatch(html, /资源包级模型字段/);
  assert.match(html, /DARK SOULS/);
});

test("AI review refill request contains only current pending fact unit identities", () => {
  const fact = {
    kind: "fact",
    entry_id: "entry-fact",
    unit_id: "unit-fact",
    payload_sha256: "a".repeat(64),
  } as ResourceIndexReviewUnitView;
  const boundary = {
    kind: "boundary",
    entry_id: "entry-boundary",
    unit_id: "unit-boundary",
    payload_sha256: "b".repeat(64),
  } as ResourceIndexReviewUnitView;
  assert.deepEqual(resourceIndexReviewRefillRequest([boundary, fact]), {
    units: [
      {
        entry_id: "entry-fact",
        unit_id: "unit-fact",
        payload_sha256: "a".repeat(64),
      },
    ],
  });
});

test("AI review refill notice reports real improvements, unresolved targets, and failures", () => {
  const completed = {
    refill_id: "refill-a",
    unit_results: [],
    summary: {
      requested_unit_count: 3,
      attempted_unit_count: 2,
      succeeded_unit_count: 1,
      updated_unit_count: 1,
      improved_unit_count: 0,
      unresolved_unit_count: 2,
      failed_unit_count: 1,
      cancelled_unit_count: 1,
      resolved_target_count: 0,
      unresolved_target_count: 7,
    },
  } satisfies ResourceIndexReviewRefillResult;
  assert.equal(
    resourceIndexReviewRefillCompletionNotice(completed),
    "AI 已尝试 2/3 个事实审核单元；自动改善 0 个条目；仍有 7 个条目需人工处理；失败 1 个；取消 1 个；结果仍需人工保存确认",
  );
});

test("AI review refill gate names unsupported Direct-only queues", () => {
  assert.equal(
    resourceIndexReviewRefillDisabledReason({
      hasEligibleLegacyFactUnit: false,
      hasDirectReview: true,
    }),
    "当前直写审核暂不支持 AI 重新填写",
  );
  assert.equal(
    resourceIndexReviewRefillDisabledReason({
      hasEligibleLegacyFactUnit: true,
      hasDirectReview: true,
    }),
    null,
  );
  assert.equal(
    resourceIndexReviewRefillDisabledReason({
      hasEligibleLegacyFactUnit: false,
      hasDirectReview: false,
    }),
    "当前没有可由 AI 重新填写的事实审核单元",
  );
});

test("review submission readback distinguishes applied units across legacy and direct queues", () => {
  const submitted = [
    { entry_id: "entry-legacy", unit_id: "unit-legacy" },
    { entry_id: "entry-direct", unit_id: "unit-direct" },
    { entry_id: "entry-structure", unit_id: "unit-structure" },
    { entry_id: "entry-applied", unit_id: "unit-applied" },
  ];
  const review = {
    review_required: true,
    units: [
      {
        entry_id: "entry-legacy",
        unit_id: "unit-legacy",
      },
    ],
    stage1_direct_reviews: [
      {
        units: [
          {
            fact: {
              target: {
                target_kind: "item",
              },
            },
            review_binding: {
              entry_id: "entry-direct",
              unit_id: "unit-direct",
            },
          },
        ],
      },
    ],
    stage1_direct_structure_reviews: [
      {
        review_binding: {
          entry_id: "entry-structure",
          unit_id: "unit-structure",
        },
      },
    ],
  };
  assert.deepEqual(
    resourceIndexReviewReadbackSummary(submitted, review as never),
    {
      submittedUnitCount: 4,
      appliedUnitCount: 1,
      pendingUnitCount: 3,
      pendingPackageUnitCount: 0,
      pendingItemUnitCount: 1,
    },
  );
  assert.deepEqual(
    resourceIndexReviewPublishReadbackPresentation(
      {
        submittedUnitCount: 2,
        appliedUnitCount: 2,
        pendingUnitCount: 0,
        pendingPackageUnitCount: 0,
        pendingItemUnitCount: 0,
      },
      { publishedCount: 1, transitionedCount: 0, discardedCount: 0 },
    ),
    {
      notice: "回读确认 2 个审核单元已经生效；审查队列已完成发布",
      error: null,
    },
  );
  assert.deepEqual(
    resourceIndexReviewPublishReadbackPresentation(
      {
        submittedUnitCount: 2,
        appliedUnitCount: 1,
        pendingUnitCount: 1,
        pendingPackageUnitCount: 1,
        pendingItemUnitCount: 0,
      },
      { publishedCount: 1, transitionedCount: 0, discardedCount: 0 },
    ),
    {
      notice: "回读确认 1 个审核单元已经生效",
      error: "子项审核已完成，尚需确认 1 个资源包汇总；此次保存未完成包级确认",
    },
  );
});

test("review conflict readback never attributes a disappeared unit to the stale decision", () => {
  assert.deepEqual(
    resourceIndexReviewFailureReadbackPresentation(
      {
        submittedUnitCount: 1,
        appliedUnitCount: 1,
        pendingUnitCount: 0,
        pendingPackageUnitCount: 0,
        pendingItemUnitCount: 0,
      },
      {
        reviewConflict: true,
        diagnostic: "（resource.manager_review_conflict）",
      },
    ),
    {
      notice: "回读仅确认 1 个提交单元已离开待审队列，未核验具体决定",
      error:
        "审核内容已变化（resource.manager_review_conflict）；提交单元已离开待审队列，无法确认本次决定生效",
    },
  );
});

test("response-loss readback reports queue removal without claiming the decision applied", () => {
  assert.deepEqual(
    resourceIndexReviewFailureReadbackPresentation(
      {
        submittedUnitCount: 2,
        appliedUnitCount: 2,
        pendingUnitCount: 0,
        pendingPackageUnitCount: 0,
        pendingItemUnitCount: 0,
      },
      {
        reviewConflict: false,
        diagnostic: "（desktop.runtime_unavailable）",
      },
    ),
    {
      notice: "回读仅确认 2 个提交单元已离开待审队列，未核验具体决定",
      error:
        "审核结果提交失败（desktop.runtime_unavailable）；提交单元已离开可编辑待审队列，但未核验发布结果，请不要将本次操作视为成功",
    },
  );
});

test("legacy boundary structure actions stay read-only and never serialize", () => {
  const unit = {
    kind: "boundary" as const,
    entry_id: "entry-a",
    unit_id: "unit-boundary-a",
    payload_sha256: "f".repeat(64),
    automatic_payload_sha256: "e".repeat(64),
    package_name: "黑暗之魂",
    completed_at_unix_ms: 30,
    review_entries: [
      {
        review_id: "review-a",
        boundary_relative_path: "画集",
        containing_group: null,
        source_label: "画集",
        reason: "分类目录",
      },
      {
        review_id: "review-b",
        boundary_relative_path: "设定集",
        containing_group: null,
        source_label: "设定集",
        reason: "分类目录",
      },
    ],
  };
  assert.deepEqual(resourceIndexReviewSaveDecisions([unit], new Map()), []);
  assert.deepEqual(
    resourceIndexReviewDraftSaveDecisions([unit], new Map()),
    [],
  );
  assert.equal(resourceIndexReviewSavableUnitCount([unit], new Map()), 0);
});

test("review queue runtime uses dedicated load, draft, refill, cancel, and save commands", async () => {
  const previousWindow = globalThis.window;
  Object.defineProperty(globalThis, "window", {
    value: globalThis,
    configurable: true,
  });
  const submitted = {
    entry_id: "entry-a",
    unit_id: "unit-a",
    payload_sha256: "a".repeat(64),
    decision: {
      kind: "fact" as const,
      payload: {
        structure_action: null,
        field_overrides: [],
        classification_overrides: [],
        item_instruction_updates: [],
      },
    },
  };
  const refillUnit = {
    entry_id: "entry-a",
    unit_id: "unit-a",
    payload_sha256: "a".repeat(64),
  };
  mockIPC((command, payload) => {
    const request = (payload as { request: Record<string, unknown> }).request;
    if (command === "resource_manager_index_review_load") {
      assert.equal(request.command, "resource.manager_index_review_load");
      assert.deepEqual(request.payload, {});
      return {
        protocol_version: request.protocol_version,
        trace: request.trace,
        command_id: request.command_id,
        outcome: {
          status: "succeeded",
          data: { review_required: false, units: [] },
        },
      };
    }
    if (command === "resource_manager_index_review_draft_save") {
      assert.equal(request.command, "resource.manager_index_review_draft_save");
      assert.deepEqual(request.payload, { units: [submitted] });
      return {
        protocol_version: request.protocol_version,
        trace: request.trace,
        command_id: request.command_id,
        outcome: {
          status: "succeeded",
          data: { review_required: true, units: [] },
        },
      };
    }
    if (command === "resource_manager_index_review_refill") {
      assert.equal(request.command, "resource.manager_index_review_refill");
      assert.deepEqual(request.payload, { units: [refillUnit] });
      return {
        protocol_version: request.protocol_version,
        trace: request.trace,
        command_id: request.command_id,
        outcome: {
          status: "succeeded",
          data: {
            refill_id: "refill-a",
            unit_results: [
              {
                unit: refillUnit,
                outcome: "succeeded",
                attempted: true,
                payload_replaced: true,
                target_count: 2,
                resolved_target_count: 1,
                unresolved_target_count: 1,
                diagnostic_code:
                  "resource.index_review_refill_completed_review_required",
              },
            ],
            summary: {
              requested_unit_count: 1,
              attempted_unit_count: 1,
              succeeded_unit_count: 1,
              updated_unit_count: 1,
              improved_unit_count: 1,
              unresolved_unit_count: 1,
              failed_unit_count: 0,
              cancelled_unit_count: 0,
              resolved_target_count: 1,
              unresolved_target_count: 1,
            },
          },
        },
      };
    }
    if (command === "resource_manager_index_review_refill_cancel") {
      assert.equal(
        request.command,
        "resource.manager_index_review_refill_cancel",
      );
      assert.deepEqual(request.payload, { refill_id: null });
      return {
        protocol_version: request.protocol_version,
        trace: request.trace,
        command_id: request.command_id,
        outcome: {
          status: "succeeded",
          data: {
            refill_id: "refill-a",
            cancelled_unit_count: 1,
            resources_released: true,
            diagnostic_code: "resource.index_review_refill_cancelled",
          },
        },
      };
    }
    assert.equal(command, "resource_manager_index_review_save");
    assert.equal(request.command, "resource.manager_index_review_save");
    assert.deepEqual(request.payload, { units: [submitted] });
    return {
      protocol_version: request.protocol_version,
      trace: request.trace,
      command_id: request.command_id,
      outcome: {
        status: "succeeded",
        data: {
          outcomes: [
            {
              entry_id: "entry-a",
              unit_id: "unit-a",
              payload_sha256: "a".repeat(64),
              status: "published",
              code: null,
            },
          ],
          remaining_unit_count: 0,
          review_complete: true,
        },
      },
    };
  });
  try {
    const loaded = await resourceManagerRuntime.loadIndexReview({});
    assert.equal(loaded.review_required, false);
    const drafted = await resourceManagerRuntime.saveIndexReviewDraft({
      units: [submitted],
    });
    assert.equal(drafted.review_required, true);
    const refilled = await resourceManagerRuntime.refillIndexReview({
      units: [refillUnit],
    });
    assert.equal(refilled.refill_id, "refill-a");
    assert.equal(refilled.summary.resolved_target_count, 1);
    const cancelled = await resourceManagerRuntime.cancelIndexReviewRefill({
      refill_id: null,
    });
    assert.equal(cancelled.cancelled_unit_count, 1);
    assert.equal(cancelled.resources_released, true);
    const saved = await resourceManagerRuntime.saveIndexReview({
      units: [submitted],
    });
    assert.equal(saved.review_complete, true);
  } finally {
    clearMocks();
    if (previousWindow === undefined) {
      Reflect.deleteProperty(globalThis, "window");
    } else {
      Object.defineProperty(globalThis, "window", {
        value: previousWindow,
        configurable: true,
      });
    }
  }
});

test("lightweight source summary uses only direct metadata", () => {
  const summary = resourceItemTechnicalSummary({
    item_id: "item-a",
    source_labels: ["原画.zip"],
    boundary_kind: "single_file",
    containing_group: null,
    indexing_note: "",
    source_refs: [
      {
        relative_ref: "原画.zip",
        role: "resource_boundary",
      },
    ],
    script_facts: {
      total_size_bytes: 4_096,
      modified_at_unix_ms: 1_000,
      inspected_at_unix_ms: 2_000,
      detected_formats: ["zip"],
      facets: [],
      completeness: "complete",
      lightweight_technical: {
        kind: "file",
        file_extension: "zip",
        file_size_bytes: 4_096,
        modified_at_unix_ms: 1_000,
        direct_child_count: null,
        probe_version: 1,
        source_fingerprint_sha256: "c".repeat(64),
      },
    },
    llm_semantics: {
      name: null,
      names: {
        origin_regions: [],
        official_original_names: [],
        chinese_names: [],
        english_names: [],
        aliases: [],
        edition_and_version_labels: [],
      },
      aliases: [],
      description: null,
      short_summary: null,
      long_summary: null,
      category: null,
      keywords: [],
      tags: [],
      creators: [],
      series: null,
      languages: [],
      external_references: [],
      external_evaluations: [],
      pipeline_fields: {},
      provenance: null,
    },
    knowledge_indexed: false,
    information_indexed: false,
  });
  assert.match(summary, /zip/);
  assert.match(summary, /4\.0 KB/);
  assert.doesNotMatch(summary, /修改于|子项|fingerprint|probe/i);
});

test("Stage 1 Direct selection stays on the ordinary package path with a minimal snapshot", () => {
  const snapshot = completedFactStage().fact_snapshot;
  assert.notEqual(snapshot, null);
  if (snapshot === null) throw new Error("expected fact snapshot");
  const resource = {
    entry_id: "entry-direct",
    record_revision: 12,
    index_execution: { last_feedback_code: "resource.stage1.direct_published" },
    index_stage: {
      ...completedFactStage(),
      fact_snapshot: {
        ...snapshot,
        item_ids: [],
        required_facts: [],
        script_values: [],
        generated_values: [],
        classifications: [],
      },
      boundary_review: [],
    },
    items: [
      {
        item_id: "item-a",
        llm_semantics: {
          pipeline_fields: {
            "stage1_direct.identity": {},
            "stage1_direct.classification": "resource.document",
          },
        },
      },
      {
        item_id: "item-b",
        llm_semantics: { pipeline_fields: {} },
      },
    ],
  } as unknown as ResourceManagerResourceInfo;

  const selections = resourceManagerStage1PackageSelections(
    [resource],
    new Set(["entry-direct"]),
    new Set([resourceItemSelectionKey("entry-direct", "item-b")]),
  );
  assert.deepEqual(selections, [
    {
      entry_id: "entry-direct",
      expected_revision: 12,
      target_item_ids: ["item-b"],
    },
  ]);
  assert.doesNotMatch(JSON.stringify(selections), /fact_snapshot|precondition/);
});

test("one package request carries package-wide and subset targets without item admission", () => {
  const resources = [
    {
      entry_id: "entry-package",
      record_revision: 3,
      items: [{ item_id: "item-a" }, { item_id: "item-b" }],
    },
    {
      entry_id: "entry-exact",
      record_revision: 4,
      items: [{ item_id: "item-c" }, { item_id: "item-d" }],
    },
  ] as unknown as ResourceManagerResourceInfo[];
  const selected = resourceManagerStage1PackageSelections(
    resources,
    new Set(["entry-package", "entry-exact"]),
    new Set([resourceItemSelectionKey("entry-exact", "item-d")]),
  );

  assert.deepEqual(selected, [
    {
      entry_id: "entry-exact",
      expected_revision: 4,
      target_item_ids: ["item-d"],
    },
    {
      entry_id: "entry-package",
      expected_revision: 3,
      target_item_ids: [],
    },
  ]);
});

test("item selection never falls through to an implicit whole package", () => {
  const itemKey = resourceItemSelectionKey("entry-subset", "item-a");
  const packageItemKeys = new Set([
    itemKey,
    resourceItemSelectionKey("entry-subset", "item-b"),
  ]);
  let selection: ReturnType<typeof resourceManagerNextItemSelection> = {
    selectedEntryIds: new Set(),
    selectedItemKeys: new Set(),
    wholePackageEntryIds: new Set(),
  };

  selection = resourceManagerNextItemSelection(
    selection,
    "entry-subset",
    itemKey,
    packageItemKeys,
    true,
  );
  assert.deepEqual(selection.selectedEntryIds, new Set(["entry-subset"]));
  assert.deepEqual(selection.selectedItemKeys, new Set([itemKey]));
  assert.deepEqual(selection.wholePackageEntryIds, new Set());

  selection = resourceManagerNextItemSelection(
    selection,
    "entry-subset",
    itemKey,
    packageItemKeys,
    false,
  );
  assert.deepEqual(selection.selectedEntryIds, new Set());
  assert.deepEqual(selection.selectedItemKeys, new Set());

  selection = resourceManagerNextItemSelection(
    selection,
    "entry-subset",
    itemKey,
    packageItemKeys,
    true,
  );

  selection = resourceManagerNextPackageSelection(
    selection,
    "entry-subset",
    packageItemKeys,
    true,
  );
  assert.deepEqual(selection.selectedEntryIds, new Set(["entry-subset"]));
  assert.deepEqual(selection.selectedItemKeys, new Set());
  assert.deepEqual(selection.wholePackageEntryIds, new Set(["entry-subset"]));

  selection = resourceManagerNextPackageSelection(
    selection,
    "entry-subset",
    packageItemKeys,
    false,
  );
  assert.deepEqual(selection.selectedEntryIds, new Set());
  assert.deepEqual(selection.selectedItemKeys, new Set());
  assert.deepEqual(selection.wholePackageEntryIds, new Set());
});

test("Stage 2 candidate count only uses credential-derived admissions", () => {
  const resources = [
    {
      entry_id: "entry-stage2",
      record_revision: 7,
      items: [
        { item_id: "item-new" },
        { item_id: "item-complete" },
        { item_id: "item-stage1-missing" },
        { item_id: "item-historical" },
      ],
      stage2_admissions: [
        {
          item_id: "item-new",
          status: "eligible",
          reason_code: "resource.stage2.admission.eligible",
        },
        {
          item_id: "item-complete",
          status: "eligible",
          reason_code: "resource.stage2.admission.eligible",
        },
        {
          item_id: "item-stage1-missing",
          status: "identity_incomplete",
          reason_code: "resource.stage2.admission.identity_incomplete",
        },
        {
          item_id: "item-historical",
          status: "historical_terminal",
          reason_code: "resource.stage2.admission.historical_terminal",
        },
      ],
    },
  ] as unknown as ResourceManagerResourceInfo[];

  const packageSelections = resourceManagerStage2PackageSelections(
    resources,
    new Set(["entry-stage2"]),
    new Set(),
  );
  assert.deepEqual(packageSelections, [
    {
      entry_id: "entry-stage2",
      expected_revision: 7,
      target_item_ids: [],
    },
  ]);
  assert.equal(
    resourceManagerStage2CandidateCount(resources, packageSelections),
    2,
  );

  const explicitSelections = resourceManagerStage2PackageSelections(
    resources,
    new Set(["entry-stage2"]),
    new Set([resourceItemSelectionKey("entry-stage2", "item-complete")]),
  );
  assert.equal(
    resourceManagerStage2CandidateCount(resources, explicitSelections),
    1,
  );
});

test("Stage 2 sends package and explicit-item selections in one IPC", async () => {
  const previousWindow = globalThis.window;
  Object.defineProperty(globalThis, "window", {
    value: globalThis,
    configurable: true,
  });
  let submissionCount = 0;
  const selections = [
    {
      entry_id: "entry-exact",
      expected_revision: 4,
      target_item_ids: ["item-d"],
    },
    {
      entry_id: "entry-package",
      expected_revision: 3,
      target_item_ids: [],
    },
  ];
  mockIPC((command, payload) => {
    submissionCount += 1;
    assert.equal(command, "resource_manager_stage2_start");
    const envelope = payload as { request: Record<string, unknown> };
    assert.equal(envelope.request.command, "resource.manager_stage2_start");
    assert.deepEqual(envelope.request.payload, { selections });
    return {
      protocol_version: envelope.request.protocol_version,
      trace: envelope.request.trace,
      command_id: envelope.request.command_id,
      outcome: {
        status: "succeeded",
        data: {
          started_item_count: 2,
          skipped_completed_item_count: 1,
          skipped_stage1_required_item_count: 0,
          skipped_unsupported_item_count: 0,
        },
      },
    };
  });
  try {
    const result = await resourceManagerRuntime.startStage2({ selections });
    assert.equal(submissionCount, 1);
    assert.equal(result.started_item_count, 2);
  } finally {
    clearMocks();
    if (previousWindow === undefined) {
      Reflect.deleteProperty(globalThis, "window");
    } else {
      Object.defineProperty(globalThis, "window", {
        value: previousWindow,
        configurable: true,
      });
    }
  }
});

test("knowledge index sends local and external selections in one IPC", async () => {
  const previousWindow = globalThis.window;
  Object.defineProperty(globalThis, "window", {
    value: globalThis,
    configurable: true,
  });
  let submissionCount = 0;
  const selections = [
    {
      source_kind: "local" as const,
      entry_id: "entry-package",
      selected_item_ids: ["item-d"],
    },
    {
      source_kind: "external" as const,
      module_id: "music",
      module_resource_id: 21,
      selected_item_ids: [22],
    },
  ];
  mockIPC((command, payload) => {
    submissionCount += 1;
    assert.equal(command, "resource_manager_stage3_knowledge_batch_start");
    const envelope = payload as { request: Record<string, unknown> };
    assert.equal(
      envelope.request.command,
      "resource.stage3.knowledge_batch.start",
    );
    assert.deepEqual(envelope.request.payload, {
      selections,
      reindex: false,
    });
    return {
      protocol_version: envelope.request.protocol_version,
      trace: envelope.request.trace,
      command_id: envelope.request.command_id,
      outcome: {
        status: "succeeded",
        data: {
          batch_id: "knowledge-batch-1",
          reindex: false,
          packages: [],
        },
      },
    };
  });
  try {
    const result = await resourceManagerRuntime.startStage3KnowledgeBatch({
      selections,
      reindex: false,
    });
    assert.equal(submissionCount, 1);
    assert.equal(result.batch_id, "knowledge-batch-1");
  } finally {
    clearMocks();
    if (previousWindow === undefined) {
      Reflect.deleteProperty(globalThis, "window");
    } else {
      Object.defineProperty(globalThis, "window", {
        value: previousWindow,
        configurable: true,
      });
    }
  }
});

test("Stage 2 additional prompt save uses the pipeline generation fence", async () => {
  const previousWindow = globalThis.window;
  Object.defineProperty(globalThis, "window", {
    value: globalThis,
    configurable: true,
  });
  mockIPC((command, payload) => {
    assert.equal(command, "resource_manager_stage2_additional_prompt_save");
    const envelope = payload as { request: Record<string, unknown> };
    assert.equal(
      envelope.request.command,
      "resource.manager_stage2_additional_prompt_save",
    );
    assert.deepEqual(envelope.request.payload, {
      expected_generation: 8,
      additional_prompt: "统一检查资源归属。",
    });
    return {
      protocol_version: envelope.request.protocol_version,
      trace: envelope.request.trace,
      command_id: envelope.request.command_id,
      outcome: {
        status: "succeeded",
        data: {
          pipelines: {
            catalog_id: "stage2",
            generation: 9,
            additional_prompt: "统一检查资源归属。",
            bindings: [],
            pipelines: [],
          },
        },
      },
    };
  });
  try {
    const result = await resourceManagerRuntime.saveStage2AdditionalPrompt({
      expected_generation: 8,
      additional_prompt: "统一检查资源归属。",
    });
    assert.equal(result.pipelines.generation, 9);
  } finally {
    clearMocks();
    if (previousWindow === undefined) {
      Reflect.deleteProperty(globalThis, "window");
    } else {
      Object.defineProperty(globalThis, "window", {
        value: previousWindow,
        configurable: true,
      });
    }
  }
});

test("Stage 2 node prompt save targets one frozen pipeline version", async () => {
  const previousWindow = globalThis.window;
  Object.defineProperty(globalThis, "window", {
    value: globalThis,
    configurable: true,
  });
  mockIPC((command, payload) => {
    assert.equal(command, "resource_manager_stage2_prompt_save");
    const envelope = payload as { request: Record<string, unknown> };
    assert.equal(
      envelope.request.command,
      "resource.manager_stage2_prompt_save",
    );
    assert.deepEqual(envelope.request.payload, {
      expected_generation: 4,
      pipeline_id: "stage2.pipeline.text",
      pipeline_version: 4,
      prompt_entry_id: "stage2.prompt.text.tags",
      task_template: "只填写标签并复查。",
    });
    return {
      protocol_version: envelope.request.protocol_version,
      trace: envelope.request.trace,
      command_id: envelope.request.command_id,
      outcome: {
        status: "succeeded",
        data: {
          pipelines: {
            catalog_id: "stage2",
            generation: 5,
            bindings: [],
            pipelines: [],
          },
        },
      },
    };
  });
  try {
    const result = await resourceManagerRuntime.saveStage2Prompt({
      expected_generation: 4,
      pipeline_id: "stage2.pipeline.text",
      pipeline_version: 4,
      prompt_entry_id: "stage2.prompt.text.tags",
      task_template: "只填写标签并复查。",
    });
    assert.equal(result.pipelines.generation, 5);
  } finally {
    clearMocks();
    if (previousWindow === undefined) {
      Reflect.deleteProperty(globalThis, "window");
    } else {
      Object.defineProperty(globalThis, "window", {
        value: previousWindow,
        configurable: true,
      });
    }
  }
});

test("runtime routes the simple Stage 1 structure and package rejection contracts", async () => {
  const previousWindow = globalThis.window;
  Object.defineProperty(globalThis, "window", {
    value: globalThis,
    configurable: true,
  });
  mockIPC((command, payload) => {
    const envelope = payload as { request: Record<string, unknown> };
    if (command === "resource_manager_stage1_structure_load") {
      assert.equal(
        envelope.request.command,
        "resource.manager_stage1_structure_load",
      );
      assert.deepEqual(envelope.request.payload, { entry_id: "entry-a" });
      return {
        protocol_version: envelope.request.protocol_version,
        trace: envelope.request.trace,
        command_id: envelope.request.command_id,
        outcome: {
          status: "succeeded",
          data: {
            entry_id: "entry-a",
            package_name: "舰队collection",
            nodes: [],
            selected_paths: ["官方漫画"],
          },
        },
      };
    }
    if (command === "resource_manager_stage1_structure_replace") {
      assert.equal(
        envelope.request.command,
        "resource.manager_stage1_structure_replace",
      );
      const requestPayload = envelope.request.payload as {
        entry_id: string;
        selected_paths: string[];
        continuation?: Record<string, unknown>;
      };
      const selectedPaths = requestPayload.selected_paths;
      assert.equal(requestPayload.entry_id, "entry-a");
      assert.ok(
        selectedPaths.length === 0 ||
          (selectedPaths.length === 1 && selectedPaths[0] === "官方漫画"),
      );
      if (requestPayload.continuation !== undefined) {
        assert.deepEqual(requestPayload.continuation, {
          session_id: "session-a",
          generation: 3,
          source_draft_revision: 4,
          source_fence_sha256: "a".repeat(64),
          review_binding: {
            entry_id: "entry-a",
            unit_id: "unit-a",
            payload_sha256: "b".repeat(64),
            automatic_payload_sha256: "c".repeat(64),
            operator_revision: 5,
          },
        });
      }
      return {
        protocol_version: envelope.request.protocol_version,
        trace: envelope.request.trace,
        command_id: envelope.request.command_id,
        outcome: {
          status: "succeeded",
          data: {
            entry_id: "entry-a",
            selected_paths: selectedPaths,
            resource_item_count: selectedPaths.length,
            added_item_ids: [],
            removed_item_ids: [],
            catalog: {
              scope: {
                scan_scope_id: "scope-a",
                root_display_name: "测试资源",
                activated_at_unix_ms: 1,
                generation: 2,
              },
              resources: [],
              loaded_at_unix_ms: 2,
            },
          },
        },
      };
    }
    assert.equal(command, "resource_manager_stage1_candidate_reject");
    assert.equal(
      envelope.request.command,
      "resource.manager_stage1_candidate_reject",
    );
    assert.deepEqual(envelope.request.payload, { entry_id: "entry-a" });
    return {
      protocol_version: envelope.request.protocol_version,
      trace: envelope.request.trace,
      command_id: envelope.request.command_id,
      outcome: {
        status: "succeeded",
        data: {
          entry_id: "entry-a",
          rejected: true,
          discarded_candidate_count: 3,
        },
      },
    };
  });
  try {
    const loaded = await resourceManagerRuntime.loadStage1Structure({
      entry_id: "entry-a",
    });
    assert.deepEqual(loaded.selected_paths, ["官方漫画"]);
    const replaced = await resourceManagerRuntime.replaceStage1Structure({
      entry_id: "entry-a",
      selected_paths: ["官方漫画"],
      icon_changes_by_relative_path: {},
    });
    assert.equal(replaced.resource_item_count, 1);
    assert.equal(replaced.catalog.scope.generation, 2);
    const emptied = await resourceManagerRuntime.replaceStage1Structure({
      entry_id: "entry-a",
      selected_paths: [],
      icon_changes_by_relative_path: {},
    });
    assert.equal(emptied.resource_item_count, 0);
    assert.deepEqual(emptied.selected_paths, []);
    const continued = await resourceManagerRuntime.replaceStage1Structure({
      entry_id: "entry-a",
      selected_paths: ["官方漫画"],
      icon_changes_by_relative_path: {},
      continuation: {
        session_id: "session-a",
        generation: 3,
        source_draft_revision: 4,
        source_fence_sha256: "a".repeat(64),
        review_binding: {
          entry_id: "entry-a",
          unit_id: "unit-a",
          payload_sha256: "b".repeat(64),
          automatic_payload_sha256: "c".repeat(64),
          operator_revision: 5,
        },
      },
    });
    assert.equal(continued.resource_item_count, 1);
    const rejected = await resourceManagerRuntime.rejectStage1Candidates({
      entry_id: "entry-a",
    });
    assert.equal(rejected.discarded_candidate_count, 3);
  } finally {
    clearMocks();
    if (previousWindow === undefined) {
      Reflect.deleteProperty(globalThis, "window");
    } else {
      Object.defineProperty(globalThis, "window", {
        value: previousWindow,
        configurable: true,
      });
    }
  }
});
