import { useEffect, useState } from "react";
import { createRoot } from "react-dom/client";

import type {
  ExternalIndexV2Entry,
  ResourceIndexScheme,
  ResourceManagerCatalogLoadResult,
  ResourceManagerResourceInfo,
} from "../../.tmp/yichen-contracts/index.js";
import "../../apps/yichen-desktop-ui/src/design/tokens.css";
import "../../apps/yichen-desktop-ui/src/styles.css";
import "../../apps/yichen-desktop-ui/src/components/resources/resource-manager-view.css";
import { ResourceManagerView } from "../../apps/yichen-desktop-ui/src/components/resources/resource-manager-view.js";
import type { ResourceManagerRuntimePort } from "../../apps/yichen-desktop-ui/src/platform/resource-manager-runtime.js";

type FixtureCall = Readonly<{
  at: number;
  method: string;
  request: unknown;
  mutation: boolean;
}>;

type FixtureHandle = Readonly<{
  clearCalls: () => void;
  getCalls: () => readonly FixtureCall[];
  getMutationCalls: () => readonly FixtureCall[];
  getResources: () => readonly ResourceManagerResourceInfo[];
}>;

declare global {
  interface Window {
    __resourceTableControlFixture?: FixtureHandle;
  }
}

const now = Date.UTC(2026, 8, 6, 8, 0, 0);
const callLog: FixtureCall[] = [];
const callListeners = new Set<() => void>();
const startsWithCredentialReadPending =
  new URLSearchParams(globalThis.location.search).get("pending") === "true";

function serializable(value: unknown): unknown {
  if (value === undefined) return null;
  try {
    return JSON.parse(JSON.stringify(value)) as unknown;
  } catch {
    return String(value);
  }
}

function notifyCallListeners(): void {
  for (const listener of callListeners) listener();
}

function recordCall(
  method: string,
  request: unknown = null,
  mutation = false,
): void {
  callLog.push({
    at: Date.now(),
    method,
    request: serializable(request),
    mutation,
  });
  notifyCallListeners();
}

function clearCalls(): void {
  callLog.splice(0, callLog.length);
  notifyCallListeners();
}

function iconDescriptor(
  fallback_kind: "music" | "video" | "text" | "archive" | "unknown",
) {
  return {
    fallback_kind,
    has_custom_icon: false,
    presentation_revision: 1,
  } as const;
}

function makeItem(
  itemId: string,
  displayName: string,
  legacy: boolean,
  informationIndexed: boolean,
) {
  return {
    item_id: itemId,
    source_labels: [displayName],
    boundary_kind: "single_file",
    containing_group: "fixture/资料",
    indexing_note: "纯 mock fixture；不连接本机资源凭证。",
    source_refs: [{ relative_ref: displayName, role: "resource_boundary" }],
    script_facts: {
      total_size_bytes: 32_768,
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
        official_original_names: [displayName],
        chinese_names: [],
        english_names: [],
        aliases: [],
        edition_and_version_labels: [],
      },
      name: null,
      aliases: [],
      description: legacy
        ? "包含一个只读的旧字段，用于校准确认流程。"
        : "当前字段已完成信息索引，用于绿色状态对照。",
      short_summary: null,
      long_summary: null,
      category: "document",
      keywords: [],
      tags: legacy ? ["旧字段", "Failed 5"] : ["当前字段", "绿色对照"],
      creators: [],
      series: null,
      languages: ["zh-CN"],
      external_references: [],
      external_evaluations: [],
      pipeline_fields: {},
      provenance: null,
    },
    knowledge_indexed: informationIndexed,
    information_indexed: informationIndexed,
  };
}

function makeResource(
  entryId: string,
  resourceId: number,
  packageName: string,
  status: number,
  item: ReturnType<typeof makeItem>,
  legacy: boolean,
  informationIndexed: boolean,
) {
  return {
    entry_id: entryId,
    resource_id: resourceId,
    record_revision: 4,
    package_name: packageName,
    absolute_folder_path: `C:\\resource-table-control-fixture\\${entryId}`,
    credential_absolute_path: `C:\\resource-table-control-fixture\\${entryId}.ycr`,
    credential_file_name: `${entryId}.ycr`,
    credential_revision: 2,
    credential_updated_at_unix_ms: now,
    credential_modified_at_unix_ms: now,
    credential_size_bytes: 1_024,
    status,
    source_issue: null,
    index_execution: {
      attempt_count: 0,
      max_attempts: 3,
      next_retry_at_unix_ms: null,
      last_feedback_code: null,
      completed_stages: [],
    },
    total_size_bytes: item.script_facts.total_size_bytes,
    is_latest: true,
    category: "document",
    keywords: [],
    item_count: 1,
    item_summary: [],
    script_facts: {
      boundary_kind: "directory",
      primary_entry_ref: ".",
      folder_modified_at_unix_ms: now,
      indexed_folder_modified_at_unix_ms: now,
      total_size_bytes: item.script_facts.total_size_bytes,
      observed_at_unix_ms: now,
      extractor_id: "resource.table_control_fixture",
      extractor_version: "1",
      completeness: "complete",
    },
    llm_semantics: {
      category: "document",
      keywords: [],
      short_summary: "资源表控制 UI 的纯 mock 目录投影",
      long_summary: null,
      tags: [],
      aliases: [],
      creators: [],
      series: null,
      languages: ["zh-CN"],
      external_references: [],
      external_evaluations: [],
      custom_fields: {},
      provenance: null,
    },
    items: [item],
    user_metadata_by_item_id: {},
    information_preview_by_item_id: {},
    stage2_admissions: [],
    artifact_refs: [],
    orphaned_artifacts: [],
    index_document_revision: legacy ? 3 : null,
    index_stage: {
      execution_mode: "legacy_monolith",
      fact_snapshot: null,
      boundary_review: [],
      review_units: [],
      receipts: { facts: null, classifications: [], knowledge: [] },
    },
    indexed_at_unix_ms: informationIndexed ? now : null,
    update_detected: false,
    knowledge_indexed: informationIndexed,
    information_indexed: informationIndexed,
    icon_descriptors_by_item_id: {
      [item.item_id]: iconDescriptor("text"),
    },
  } as unknown as ResourceManagerResourceInfo;
}

const failedEntryId = "fixture-failed-5";
const greenEntryId = "fixture-green";
const failedItemId = "fixture-failed-5-item";
const greenItemId = "fixture-green-item";
const externalPackageId = 7001;
const externalPackageName = "角色优先资源包";
const externalItemName = "角色优先资源项";

const externalFixtureEntries: readonly ExternalIndexV2Entry[] = [
  {
    module_id: "netmusic_music",
    module_resource_id: externalPackageId,
    role: "package",
    // Intentional mismatch: presentation must use role, not resource_kind.
    resource_kind: "song",
    remote_provider: "netease",
    remote_id: "fixture-role-package",
    canonical_url: "https://example.invalid/fixture/role-package",
    user_display_name: externalPackageName,
    mechanical_name: "fixture_role_package",
    source_fields: {},
    source_content: {
      author: "纯 Mock 来源",
      description: "role=package 的 song 资源种类测试包。",
    },
    user_content: { author: null, description: null, comments: null },
    effective_content: {
      author: "纯 Mock 来源",
      description: "role=package 的 song 资源种类测试包。",
      comments: null,
    },
    content_is_preview: false,
    cover_ref: null,
    usage_pipeline: null,
    parent_module_resource_id: null,
    remote_status: "active",
    row_revision: 1,
    created_at_unix_ms: now,
    updated_at_unix_ms: now,
    knowledge_indexed: false,
  },
  {
    module_id: "netmusic_music",
    module_resource_id: 7002,
    role: "item",
    resource_kind: "song",
    remote_provider: "netease",
    remote_id: "fixture-role-item",
    canonical_url: "https://example.invalid/fixture/role-item",
    user_display_name: externalItemName,
    mechanical_name: "fixture_role_item",
    source_fields: {},
    source_content: {
      author: "纯 Mock 来源",
      description: "role=item 的同包资源项。",
    },
    user_content: { author: null, description: null, comments: null },
    effective_content: {
      author: "纯 Mock 来源",
      description: "role=item 的同包资源项。",
      comments: null,
    },
    content_is_preview: false,
    cover_ref: null,
    usage_pipeline: null,
    parent_module_resource_id: externalPackageId,
    remote_status: "active",
    row_revision: 1,
    created_at_unix_ms: now,
    updated_at_unix_ms: now,
    knowledge_indexed: false,
  },
];

let resources: ResourceManagerResourceInfo[] = [
  makeResource(
    failedEntryId,
    5105,
    "Failed 5 · 旧字段资源包",
    5,
    makeItem(failedItemId, "旧字段说明.txt", true, false),
    true,
    false,
  ),
  makeResource(
    greenEntryId,
    5106,
    "绿色 · 当前字段资源包",
    2,
    makeItem(greenItemId, "当前字段说明.txt", false, true),
    false,
    true,
  ),
];
let catalogGeneration = 11;
let legacyReadAvailable = true;
let credentialReadPending = startsWithCredentialReadPending;

function scope() {
  return {
    scan_scope_id: "resource-table-control-fixture",
    root_display_name: "资源表控制 UI 纯 Mock 工作区",
    activated_at_unix_ms: now,
    generation: catalogGeneration,
  };
}

function catalogLoadResult(): ResourceManagerCatalogLoadResult {
  return {
    scope: scope(),
    resources,
    credential_read_pending: credentialReadPending,
    database_published_at_unix_ms: now,
    loaded_at_unix_ms: Date.now(),
  } as ResourceManagerCatalogLoadResult;
}

function snapshot(kind: "refresh" | "scan" = "refresh") {
  return {
    kind,
    scope: scope(),
    report: {
      scanned_directory_count: 2,
      changed_resource_count: 0,
      unchanged_resource_count: resources.length,
      rejected_credential_count: 0,
      scan_issue_count: 0,
      resources,
    },
    refreshed_at_unix_ms: Date.now(),
  };
}

function cleanupResource(resource: ResourceManagerResourceInfo) {
  const hasLegacyField =
    resource.entry_id === failedEntryId && legacyReadAvailable;
  if (!hasLegacyField) return { resource, changed: false };
  return {
    changed: true,
    resource: {
      ...resource,
      record_revision: resource.record_revision + 1,
      items: resource.items.map((item) => ({
        ...item,
        llm_semantics: {
          ...item.llm_semantics,
          pipeline_fields: {},
        },
      })),
    } as ResourceManagerResourceInfo,
  };
}

const scheme = {
  schema_version: 1,
  revision: 7,
  profile_id: "fixture",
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

const tinyPng =
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

type RuntimeHandler = (...args: readonly unknown[]) => Promise<unknown>;

const runtimeHandlers: Readonly<Record<string, RuntimeHandler>> = {
  load: async (request) => {
    recordCall("load", request);
    const result = catalogLoadResult();
    // The pending scene becomes readable only after the manual shared reload.
    credentialReadPending = false;
    return result;
  },
  refresh: async (request) => {
    recordCall("refresh", request, true);
    return { snapshot: snapshot() };
  },
  cleanupObsoleteFields: async (request) => {
    recordCall("cleanupObsoleteFields", request, true);
    const selections =
      typeof request === "object" && request !== null
        ? ((
            request as Readonly<{
              selections?: readonly { entry_id: string }[];
            }>
          ).selections ?? [])
        : [];
    const outcomes = selections.flatMap((selection) => {
      const current = resources.find(
        (resource) => resource.entry_id === selection.entry_id,
      );
      if (current === undefined) return [];
      const cleaned = cleanupResource(current);
      if (cleaned.changed) {
        legacyReadAvailable = false;
        resources = resources.map((resource) =>
          resource.entry_id === selection.entry_id
            ? cleaned.resource
            : resource,
        );
        return [
          {
            disposition: "applied",
            resource: cleaned.resource,
            removed_field_count: 1,
            removed_definition_count: 1,
            error_code: null,
            resource_projection_refresh_required: false,
          },
        ];
      }
      return [
        {
          disposition: "no_changes",
          resource: current,
          removed_field_count: 0,
          removed_definition_count: 0,
          error_code: null,
          resource_projection_refresh_required: false,
        },
      ];
    });
    catalogGeneration += 1;
    return {
      catalog_generation: catalogGeneration,
      catalog_refresh_required: false,
      catalog_error_code: null,
      outcomes,
    };
  },
  readIndex: async (request) => {
    recordCall("readIndex", request);
    const resourceId =
      typeof request === "object" && request !== null
        ? (request as Readonly<{ resource_id?: number }>).resource_id
        : null;
    const itemId =
      typeof request === "object" && request !== null
        ? ((request as Readonly<{ item_id?: string | null }>).item_id ?? null)
        : null;
    return {
      resource_id: resourceId,
      item_id: itemId,
      sections:
        resourceId === 5105 && itemId === failedItemId
          ? [
              {
                record_id: "fixture-legacy-field-section",
                publication_revision: 3,
                stage_id: "stage2",
                item_id: failedItemId,
                compatibility: "current",
                source_locators: [],
                extensions: [],
                fields: legacyReadAvailable
                  ? [
                      {
                        stable_field_key: "legacy.fixture.note",
                        compatibility: "removed_legacy",
                        current_definition: null,
                        frozen_definition: { display_name: "演示旧字段" },
                        values: [
                          "旧字段仍可只读查看；确认校准后会从 mock 资源凭证投影移除。",
                        ],
                      },
                    ]
                  : [],
              },
            ]
          : [],
    };
  },
  loadIndexReview: async (request) => {
    recordCall("loadIndexReview", request);
    return {
      review_required: false,
      units: [],
      stage1_direct_reviews: [],
      stage1_direct_structure_reviews: [],
      invalid_entries: [],
    };
  },
  loadIndexScheme: async (request) => {
    recordCall("loadIndexScheme", request);
    return {
      scheme,
      prompt_previews: [],
      stage1_field_contracts: [],
      stage1_workflow: {
        schema_version: 1,
        engine_id: "resource.table_control_fixture",
        workflow_revision: 1,
        digest: "resource-table-control-fixture",
        nodes: [],
        edges: [],
      },
    };
  },
  pipelineCatalog: async (request) => {
    recordCall("pipelineCatalog", request);
    return {
      generation: 1,
      pipelines: [],
      compiled_plans: [],
      registry_diagnostics: [],
    };
  },
  loadExecutionBinding: async (request) => {
    recordCall("loadExecutionBinding", request);
    return {
      target: {
        target_id: "resource-table-control-fixture",
        pipeline_id: "resource.index",
        route_group_id: "default",
        definition_version: 1,
        operation: "chat",
        required_capabilities: [],
      },
      binding: {
        target_id: "resource-table-control-fixture",
        intent: { kind: "use_default" },
        revision: 1,
        updated_at_unix_ms: now,
      },
      route_catalog: null,
    };
  },
  loadStage2Settings: async () => ({
    classification_source: "stage1_shared_scheme",
    stage1_scheme_revision: scheme.revision,
    stage1_profile_id: scheme.profile_id,
    stage1_classifications: [],
    pipelines: {
      catalog_id: "resource-table-control-fixture",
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
  }),
  loadIndexActivity: async (request) => {
    recordCall("loadIndexActivity", request);
    return {
      activities: [],
      snapshot_revision: 1,
      unchanged: false,
      has_active_work: false,
      recommended_poll_after_ms: 60_000,
      loaded_at_unix_ms: now,
    };
  },
  index: async (request) => {
    recordCall("index", request, true);
    return {
      batches: [],
      runs: [],
      skipped_current_count: 0,
      skipped_active_count: 0,
      skipped_unavailable_count: 0,
    };
  },
  startStage2: async (request) => {
    recordCall("startStage2", request, true);
    return {
      started_item_count: 0,
      skipped_completed_item_count: 0,
      skipped_stage1_required_item_count: 0,
      skipped_unsupported_item_count: 0,
      sessions: [],
    };
  },
  removeMissing: async (request) => {
    recordCall("removeMissing", request, true);
    return {
      scope: scope(),
      resources,
      removed_entry_ids: [],
      removed_at_unix_ms: Date.now(),
    };
  },
  getLocalDetail: async (request) => {
    recordCall("getLocalDetail", request);
    const entryId =
      typeof request === "object" && request !== null
        ? (request as Readonly<{ entry_id?: string }>).entry_id
        : undefined;
    const resource = resources.find(
      (candidate) => candidate.entry_id === entryId,
    );
    if (resource === undefined) {
      throw new Error("fixture.local_detail_not_found");
    }
    return {
      resource,
      catalog_generation: catalogGeneration,
      user_metadata_by_item_id: resource.user_metadata_by_item_id,
      icon_descriptors_by_item_id: resource.icon_descriptors_by_item_id ?? {},
      presentation_revision: 1,
    };
  },
  previewLocalItemIcon: async (request) => {
    recordCall("previewLocalItemIcon", request);
    return {
      media_type: "image/png",
      bytes_base64: tinyPng,
      presentation_revision: 1,
    };
  },
  externalV2List: async (request) => {
    recordCall("externalV2List", request);
    const parentModuleResourceId =
      typeof request === "object" && request !== null
        ? (
            request as Readonly<{
              parent_module_resource_id?: number | null;
            }>
          ).parent_module_resource_id
        : null;
    const entries =
      parentModuleResourceId === externalPackageId
        ? externalFixtureEntries.filter(
            (entry) => entry.parent_module_resource_id === externalPackageId,
          )
        : parentModuleResourceId === null
          ? externalFixtureEntries.filter(
              (entry) => entry.parent_module_resource_id === null,
            )
          : [];
    return {
      entries,
      has_more: false,
      module_status: [
        {
          module_id: "netmusic_music",
          status: "healthy",
          error_code: null,
          error_message: null,
          entry_count: externalFixtureEntries.length,
          last_aggregate_sync_at_unix_ms: now,
        },
      ],
      next_after_module_resource_id: null,
      total_count:
        parentModuleResourceId === null ? externalFixtureEntries.length : 1,
      source_updated_at_unix_ms: now,
    };
  },
  listControlPlane: async (request) => {
    recordCall("listControlPlane", request);
    return { entries: [], next_cursor: null };
  },
  listControlPlaneTasks: async (request) => {
    recordCall("listControlPlaneTasks", request);
    return { entries: [], next_cursor: null };
  },
};

const fixtureRuntime = new Proxy({} as ResourceManagerRuntimePort, {
  get(_target, property) {
    if (typeof property !== "string") return undefined;
    const handler = runtimeHandlers[property];
    if (handler !== undefined) return handler;
    return async (...args: readonly unknown[]) => {
      recordCall(`blocked:${property}`, args[0] ?? null, true);
      throw new Error(`fixture.runtime_method_blocked:${property}`);
    };
  },
});

const fixtureHandle: FixtureHandle = {
  clearCalls,
  getCalls: () => [...callLog],
  getMutationCalls: () => callLog.filter((call) => call.mutation),
  getResources: () => resources,
};

function FixtureCallLog() {
  const [, setRevision] = useState(0);
  useEffect(() => {
    const listener = () => setRevision((revision) => revision + 1);
    callListeners.add(listener);
    return () => callListeners.delete(listener);
  }, []);
  const mutations = callLog.filter((call) => call.mutation);
  return (
    <aside
      aria-label="Mock runtime 调用记录"
      style={{
        border: "1px solid var(--color-border-default)",
        margin: "12px",
        padding: "12px",
      }}
    >
      <header style={{ alignItems: "center", display: "flex", gap: "12px" }}>
        <div>
          <strong>Mock runtime 调用记录</strong>
          <p style={{ margin: "4px 0 0" }}>
            所有写入均为内存模拟，不触发桌面命令、磁盘写入或 LLM。
          </p>
        </div>
        <button type="button" onClick={clearCalls}>
          清空调用记录
        </button>
      </header>
      <p aria-live="polite" data-fixture-mutation-count={mutations.length}>
        模拟写入调用：{mutations.length}
      </p>
      <pre
        data-fixture-call-log="true"
        style={{ maxHeight: "180px", overflow: "auto", whiteSpace: "pre-wrap" }}
      >
        {JSON.stringify(callLog, null, 2)}
      </pre>
    </aside>
  );
}

function ResourceTableControlFixture() {
  useEffect(() => {
    window.__resourceTableControlFixture = fixtureHandle;
    return () => {
      if (window.__resourceTableControlFixture === fixtureHandle) {
        delete window.__resourceTableControlFixture;
      }
    };
  }, []);

  return (
    <main data-fixture="resource-table-control-ui">
      <header style={{ margin: "16px" }}>
        <p style={{ margin: 0 }}>Yichen UI fixture</p>
        <h1>资源表控制与旧字段校准</h1>
        <p>
          固定两包两项：Failed 5
          保持危险色，绿色对照保持完成色。切换本地页后可用下方记录核对操作范围。
        </p>
      </header>
      <FixtureCallLog />
      <ResourceManagerView
        initialPage="overview"
        runtime={fixtureRuntime}
        workspaceId="resource-table-control-fixture"
      />
    </main>
  );
}

const rootElement = document.getElementById("root");
if (rootElement === null) {
  throw new Error("resource-table-control-ui-root-missing");
}
createRoot(rootElement).render(<ResourceTableControlFixture />);
