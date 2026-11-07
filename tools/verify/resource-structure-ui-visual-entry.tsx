import { createRoot } from "react-dom/client";

import type {
  ResourceIndexScheme,
  ResourceManagerCatalogLoadResult,
  ResourceManagerLocalDetailResult,
  ResourceManagerResourceInfo,
  ResourceManagerStage1StructureLoadResult,
  ResourceManagerStage1StructureNode,
} from "../../.tmp/yichen-contracts/index.js";
import "../../apps/yichen-desktop-ui/src/design/tokens.css";
import "../../apps/yichen-desktop-ui/src/styles.css";
import "../../apps/yichen-desktop-ui/src/components/resources/resource-manager-view.css";
import {
  ResourceDetailDialog,
  ResourceManagerView,
  ResourceStage1StructureDialog,
} from "../../apps/yichen-desktop-ui/src/components/resources/resource-manager-view.js";
import {
  type ResourceManagerRuntimePort,
  resourceManagerRuntime,
} from "../../apps/yichen-desktop-ui/src/platform/resource-manager-runtime.js";

const now = Date.now();
const ENTRY_ID = "visual-entry-resource";
const ITEM_ID = "visual-item-custom";

function iconDescriptor(
  fallback_kind: "music" | "video" | "text" | "archive" | "unknown",
  has_custom_icon = false,
) {
  return {
    fallback_kind,
    has_custom_icon,
    presentation_revision: has_custom_icon ? 4 : 1,
  } as const;
}

function makeItem(itemId: string, label: string) {
  return {
    item_id: itemId,
    source_labels: [label],
    boundary_kind: "single_file",
    containing_group: "示例资源",
    indexing_note: "",
    source_refs: [{ relative_ref: label, role: "resource_boundary" }],
    script_facts: {
      total_size_bytes: 24_000,
      modified_at_unix_ms: now,
      inspected_at_unix_ms: now,
      detected_formats: ["text/plain"],
      facets: [],
      completeness: "complete",
      lightweight_technical: null,
    },
    llm_semantics: {
      names: {
        origin_regions: [],
        official_original_names: [label],
        chinese_names: [],
        english_names: [],
        aliases: [],
        edition_and_version_labels: [],
      },
      name: null,
      aliases: [],
      description: "仅用于本地资源图标与展示信息的视觉样例。",
      short_summary: null,
      long_summary: null,
      category: "document",
      keywords: [],
      tags: [],
      creators: [],
      series: null,
      languages: ["zh-CN"],
      external_references: [],
      external_evaluations: [],
      pipeline_fields: {},
      provenance: null,
    },
    knowledge_indexed: false,
    information_indexed: false,
  };
}

const items = [
  makeItem("visual-item-music", "concert.flac"),
  makeItem("visual-item-video", "walkthrough.mp4"),
  makeItem("visual-item-text", "readme.txt"),
  makeItem("visual-item-archive", "source.zip"),
  makeItem("visual-item-unknown", "extensionless"),
  makeItem(ITEM_ID, "manual-cover.md"),
];

const visualResource = {
  entry_id: ENTRY_ID,
  resource_id: 701,
  record_revision: 12,
  package_name: "资源图标视觉样例",
  absolute_folder_path: "C:\\visual-fixture\\resource-icons",
  credential_absolute_path: "C:\\visual-fixture\\resource-icons.ycr",
  credential_file_name: "resource-icons.ycr",
  credential_revision: 3,
  credential_updated_at_unix_ms: now,
  credential_modified_at_unix_ms: now,
  credential_size_bytes: 2_048,
  status: 0,
  source_issue: null,
  index_execution: {
    attempt_count: 0,
    max_attempts: 3,
    next_retry_at_unix_ms: null,
    last_feedback_code: null,
    completed_stages: [],
  },
  total_size_bytes: items.length * 24_000,
  is_latest: true,
  category: "mixed_collection",
  keywords: [],
  item_count: items.length,
  item_summary: [],
  script_facts: {
    boundary_kind: "directory",
    primary_entry_ref: ".",
    folder_modified_at_unix_ms: now,
    indexed_folder_modified_at_unix_ms: null,
    total_size_bytes: items.length * 24_000,
    observed_at_unix_ms: now,
    extractor_id: "resource.visual_fixture",
    extractor_version: "1",
    completeness: "complete",
  },
  llm_semantics: {
    category: "mixed_collection",
    keywords: [],
    short_summary: "图标组件与人工展示信息的视觉样例",
    long_summary: null,
    tags: ["视觉样例"],
    aliases: [],
    creators: [],
    series: null,
    languages: ["zh-CN"],
    external_references: [],
    external_evaluations: [],
    custom_fields: {},
    provenance: null,
  },
  items,
  user_metadata_by_item_id: {
    [ITEM_ID]: {
      display_name: "人工封面展示名",
      tags: ["人工标签", "图标样例"],
      icon_source_path: null,
    },
  },
  information_preview_by_item_id: {},
  stage2_admissions: [],
  artifact_refs: [],
  orphaned_artifacts: [],
  index_document_revision: null,
  index_stage: {
    execution_mode: "legacy_monolith",
    fact_snapshot: null,
    boundary_review: [],
    review_units: [],
    receipts: { facts: null, classifications: [], knowledge: [] },
  },
  indexed_at_unix_ms: null,
  update_detected: false,
  knowledge_indexed: false,
  information_indexed: false,
  icon_descriptors_by_item_id: {
    "visual-item-music": iconDescriptor("music"),
    "visual-item-video": iconDescriptor("video"),
    "visual-item-text": iconDescriptor("text"),
    "visual-item-archive": iconDescriptor("archive"),
    "visual-item-unknown": iconDescriptor("unknown"),
    [ITEM_ID]: iconDescriptor("unknown", true),
  },
} as unknown as ResourceManagerResourceInfo;

const emptyResource: ResourceManagerResourceInfo = {
  ...visualResource,
  entry_id: "visual-entry-pending",
  resource_id: 702,
  package_name: "待确定结构的资源包",
  items: [],
  item_count: 0,
  icon_descriptors_by_item_id: {},
};

const catalogResult: ResourceManagerCatalogLoadResult = {
  scope: {
    scan_scope_id: "visual-scope",
    root_display_name: "视觉样例工作区",
    activated_at_unix_ms: now,
    generation: 4,
  },
  resources: [visualResource, emptyResource],
  database_published_at_unix_ms: null,
  loaded_at_unix_ms: now,
};

const structureNodes: ResourceManagerStage1StructureNode[] = [
  {
    relative_path: ".",
    parent_relative_path: ".",
    display_name: "资源图标视觉样例",
    kind: "directory",
    size_bytes: null,
    selected: false,
    selectable: false,
    icon: iconDescriptor("archive"),
  },
  {
    relative_path: "01-music.flac",
    parent_relative_path: ".",
    display_name: "01-music.flac",
    kind: "file",
    size_bytes: 120_000,
    selected: true,
    selectable: true,
    icon: iconDescriptor("music"),
  },
  {
    relative_path: "02-video.mp4",
    parent_relative_path: ".",
    display_name: "02-video.mp4",
    kind: "file",
    size_bytes: 240_000,
    selected: true,
    selectable: true,
    icon: iconDescriptor("video"),
  },
  {
    relative_path: "notes/readme.txt",
    parent_relative_path: "notes",
    display_name: "readme.txt",
    kind: "file",
    size_bytes: 8_000,
    selected: true,
    selectable: true,
    icon: iconDescriptor("text"),
  },
  {
    relative_path: "bundle.zip",
    parent_relative_path: ".",
    display_name: "bundle.zip",
    kind: "file",
    size_bytes: 80_000,
    selected: false,
    selectable: true,
    icon: iconDescriptor("archive"),
  },
  {
    relative_path: "README",
    parent_relative_path: ".",
    display_name: "README",
    kind: "file",
    size_bytes: 4_000,
    selected: true,
    selectable: true,
    icon: iconDescriptor("unknown", true),
  },
];

const structureResult: ResourceManagerStage1StructureLoadResult = {
  entry_id: ENTRY_ID,
  package_name: "资源图标视觉样例",
  nodes: structureNodes,
  selected_paths: structureNodes
    .filter((node) => node.selected)
    .map((node) => node.relative_path),
};

const scheme = {
  schema_version: 1,
  revision: 3,
  profile_id: "visual-fixture",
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
    common_constraints: "",
    templates: [],
  },
  prompt: "",
  custom_fields: [],
  classification_definitions: [],
  review_acknowledgements: [],
  system_fields: [],
  updated_at_unix_ms: now,
} as ResourceIndexScheme;

const localDetailResult: ResourceManagerLocalDetailResult = {
  resource: visualResource,
  catalog_generation: 4,
  user_metadata_by_item_id: visualResource.user_metadata_by_item_id,
  icon_descriptors_by_item_id: {
    ...visualResource.icon_descriptors_by_item_id,
  },
  presentation_revision: 4,
};

const visualRuntime = new Proxy(resourceManagerRuntime, {
  get(target, property, receiver) {
    switch (property) {
      case "load":
        return async () => catalogResult;
      case "loadIndexReview":
        return async () => ({
          review_required: false,
          units: [],
          stage1_direct_reviews: [],
          stage1_direct_structure_reviews: [],
          invalid_entries: [],
        });
      case "loadIndexScheme":
        return async () => ({
          scheme,
          prompt_previews: [],
          stage1_field_contracts: [],
          stage1_workflow: {
            schema_version: 1,
            engine_id: "resource.visual_fixture",
            workflow_revision: 1,
            digest: "visual-fixture",
            nodes: [
              {
                node_id: "boundary",
                label: "结构判断",
                kind: "boundary",
                condition: null,
              },
              {
                node_id: "review",
                label: "人工确认",
                kind: "review",
                condition: null,
              },
            ],
            edges: [
              { from_node: "boundary", to_node: "review", condition: null },
            ],
          },
        });
      case "pipelineCatalog":
        return async () => ({
          generation: 1,
          pipelines: [],
          compiled_plans: [],
          registry_diagnostics: [],
        });
      case "loadExecutionBinding":
        return async () => ({
          target: {
            target_id: "visual-target",
            pipeline_id: "resource.index",
            route_group_id: "default",
            definition_version: 1,
            operation: "chat",
            required_capabilities: [],
          },
          binding: {
            target_id: "visual-target",
            intent: { kind: "use_default" },
            revision: 1,
            updated_at_unix_ms: now,
          },
          route_catalog: null,
        });
      case "loadStage2Settings":
        return async () => ({
          classification_source: "stage1_shared_scheme",
          stage1_scheme_revision: scheme.revision,
          stage1_profile_id: scheme.profile_id,
          stage1_classifications: [],
          pipelines: {
            catalog_id: "visual-pipelines",
            generation: 1,
            pipelines: [],
            bindings: [],
          },
          all_fields: [],
          coverage_complete: true,
          pending_review_count: 0,
          capabilities: {
            classification_write: "stage1_settings_only",
            pipeline_write: "read_only",
          },
          loaded_at_unix_ms: now,
        });
      case "loadIndexActivity":
        return async () => ({
          activities: [],
          snapshot_revision: 0,
          unchanged: false,
          has_active_work: false,
          recommended_poll_after_ms: 3_000,
          loaded_at_unix_ms: now,
        });
      case "getLocalDetail":
        return async () => localDetailResult;
      case "previewLocalItemIcon":
        return async () => ({
          media_type: "image/png",
          bytes_base64:
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=",
          presentation_revision: 4,
        });
      case "loadStage1Structure":
        return async () => structureResult;
      case "replaceStage1Structure":
        return async () => ({
          entry_id: ENTRY_ID,
          selected_paths: structureResult.selected_paths,
          resource_item_count: structureResult.selected_paths.length,
          added_item_ids: [],
          removed_item_ids: [],
          catalog: catalogResult,
        });
      case "updateLocalItemUserMetadata":
        return async () => ({
          ...localDetailResult,
          presentation_revision: 5,
        });
      default:
        return Reflect.get(target, property, receiver);
    }
  },
}) as ResourceManagerRuntimePort;

function VisualFixture() {
  const scene = new URLSearchParams(globalThis.location.search).get("scene");
  const detail = scene === "detail";
  const structure = scene === "structure";
  return (
    <main
      className="resource-structure-ui-visual-shell"
      data-scene={scene ?? "table"}
    >
      <header className="resource-structure-ui-visual-header">
        <div>
          <p className="resource-structure-ui-visual-eyebrow">
            Yichen UI fixture
          </p>
          <h1>资源索引表 · 图标与人工展示信息</h1>
        </div>
        <nav aria-label="视觉样例状态">
          <a href="?scene=table">本地表</a>
          <a href="?scene=structure">人工结构</a>
          <a href="?scene=detail">资源详情</a>
        </nav>
      </header>
      <ResourceManagerView
        initialPage="table"
        runtime={visualRuntime}
        workspaceId="visual-workspace"
      />
      {structure ? (
        <ResourceStage1StructureDialog
          entryId={ENTRY_ID}
          runtime={visualRuntime}
          suggestedPaths={structureResult.selected_paths}
          onClose={() => undefined}
          onSaved={() => undefined}
        />
      ) : null}
      {detail ? (
        <ResourceDetailDialog
          resource={visualResource}
          itemId={ITEM_ID}
          workspaceId="visual-workspace"
          runtime={visualRuntime}
          factFieldDefinitions={[]}
          classificationDefinitions={[]}
          factPatchBusy={false}
          onFactPatch={async () => ({
            resource: visualResource,
            catalog_generation: 4,
            index_document_revision: null,
          })}
          onIndexingNoteSubmit={async () => undefined}
          onClose={() => undefined}
        />
      ) : null}
    </main>
  );
}

const rootElement = document.getElementById("root");
if (rootElement === null) {
  throw new Error("resource-structure-ui-visual-root-missing");
}
createRoot(rootElement).render(<VisualFixture />);
