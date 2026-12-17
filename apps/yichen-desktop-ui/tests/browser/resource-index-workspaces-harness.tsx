import { mockIPC } from "@tauri-apps/api/mocks";
import { createRoot } from "react-dom/client";
import { IndexCatalogVersion } from "../../src/components/resources/index-workspace/catalog-change.js";
import { ResourceDatabasePage } from "../../src/components/resources/resource-database-page.js";
import { ResourceKnowledgePage } from "../../src/components/resources/resource-knowledge-page.js";
import type { IndexWorkspaceCommand } from "../../src/platform/resource-index-workspace-runtime.js";
import "../../src/design/tokens.css";

const target = { entry_id: "entry-41", resource_id: 41, item_id: "item-a" };
const named = { ...target, package_name: "示例资源包", item_name: "已经发布" };
const material = {
  ...target,
  item_id: "item-b",
  package_name: "示例资源包",
  item_name: "尚未发布",
};
const hot = { ...material, item_id: "hot-unknown", item_name: "原运行尚在" };
const cold = {
  ...material,
  item_id: "cold-unknown",
  item_name: "原运行已断开",
};
const unreadable = {
  ...material,
  item_id: "unreadable-publication",
  item_name: "旧发布暂不可读",
};
const method = "academic";
const profile = {
  key: "retained_field",
  label: "发布时字段",
  description: "",
  kind: "text",
  count: null,
};
const historyProfile = { id: method, label: "历史分类", fields: [profile] };
const currentMethod = {
  ...historyProfile,
  label: "当前分类",
  description: "",
  reading: "阅读设置",
  requirements: "索引设置",
  max_slice_chars: null,
  fields: [],
};
const publication = "b".repeat(64);
const images = [
  {
    block: 2,
    after_text_parts: 1,
    text_char_offset: 5,
    alt: "可见样图",
    role: "inline",
    source_label: "第 2 页",
    block_in_unit: 1,
  },
  {
    block: 3,
    after_text_parts: 0,
    text_char_offset: 0,
    alt: "不可串用的第二张图",
    role: "inline",
    source_label: "第 3 页",
    block_in_unit: 1,
  },
];
const snapshot = Array.from({ length: 11 }, (_, index) => ({
  slice_id: `slice-${index + 1}`,
  title: `样本切片 ${index + 1}`,
  hierarchy: ["样本章节"],
  summary: "测试摘要",
  tags: ["样本标签"],
  attributes: { retained_field: "发布版本保存的值" },
  start_block: 2,
  end_block_exclusive: 3,
  unit_range: null,
  text_chars: 4,
  image_count: index === 0 ? images.length : 0,
}));
const ready = { state: "ready" };
const phase = (status: string) => ({ status, error: null });
const calls: Array<{
  command: IndexWorkspaceCommand;
  args: Record<string, unknown>;
}> = [];
const dirtyStates: boolean[] = [];
let queued = false;
let reconciled = false;
let freshStarted = false;
let pending = true;
let settingsFailed = false;
let databaseProfile: unknown = {
  max_slice_chars: 2_000,
  methods: [currentMethod],
};
let knowledgeProfile: unknown = {
  read_window_bytes: 4096,
  related_limit: 2,
  learn_prompt: "学习原稿\n完整段落",
  internalize_prompt: "内化原稿\n完整段落",
  fields: [],
};
const tasks: Array<Record<string, unknown>> = [];
const fixture = { calls, dirtyStates };
Object.assign(globalThis, { resourceIndexFixture: fixture });
const params = new URLSearchParams(location.search);
const lateCatalog = params.get("scenario") === "cold";
let waitingForSources = lateCatalog;
const recovery = params.get("scenario") === "recovery";
const ocrRecovery = params.get("scenario") === "ocr-recovery";
let connected = params.get("scenario") !== "reconnect";
let reconnectTried = false;

function recoveryItems() {
  const base = {
    format: "txt",
    method,
    supported: true,
    reason: null,
    prepare: phase("completed"),
    has_current_publication: false,
    database_indexed: false,
    published_methods: [],
  };
  return [
    {
      ...base,
      ...hot,
      slice: {
        ...phase(reconciled ? "queued" : "interrupted"),
        outcome_unknown: true,
        ...(!reconciled ? { recovery: "reconcile_original" } : {}),
      },
    },
    {
      ...base,
      ...cold,
      slice: {
        ...phase(freshStarted ? "queued" : "interrupted"),
        ...(!freshStarted
          ? { outcome_unknown: true, recovery: "fresh_only" }
          : {}),
      },
    },
    {
      ...base,
      ...unreadable,
      slice: phase("completed"),
      database_indexed: true,
    },
  ];
}

function ocrRecoveryItems() {
  const base = { format: "pdf", supported: true, reason: null, method, slice: phase("idle") };
  const unknown = { ...phase("interrupted"), outcome_unknown: true };
  return [
    {
      ...base,
      ...material,
      prepare: {
        ...phase("failed"),
        ocr_resumable: true,
        error: "本次模型响应超过单次上限。本轮已核实并保存 6 页。待补 2 页，首个是第 11 页。",
      },
    },
    { ...base, ...hot, prepare: { ...unknown, recovery: "reconcile_original" } },
    {
      ...base,
      ...cold,
      prepare: { ...unknown, recovery: "fresh_only", job_id: "a".repeat(32) },
    },
    { ...base, ...named, item_name: "整理尚在执行", prepare: phase("running") },
  ];
}

function windowOf<T>(rows: readonly T[], offset: number, limit: number) {
  const page = rows.slice(offset, offset + limit);
  const end = offset + page.length;
  return {
    page,
    offset,
    total: rows.length,
    next_offset: end < rows.length ? end : null,
    previous_offset: offset > 0 ? Math.max(0, offset - limit) : null,
  };
}

function makeBitmap() {
  const canvas = document.createElement("canvas");
  canvas.width = 420;
  canvas.height = 300;
  const context = canvas.getContext("2d")!;
  const image = context.createImageData(canvas.width, canvas.height);
  let seed = 0x5eed456;
  for (let i = 0; i < image.data.length; i += 4) {
    seed ^= seed << 13;
    seed ^= seed >>> 17;
    seed ^= seed << 5;
    image.data[i] = seed & 255;
    image.data[i + 1] = (seed >>> 8) & 255;
    image.data[i + 2] = (seed >>> 16) & 255;
    image.data[i + 3] = 255;
  }
  context.putImageData(image, 0, 0);
  context.fillStyle = "#367d80";
  context.fillRect(0, 0, 16, 16);
  const binary = atob(canvas.toDataURL("image/png").split(",")[1]!);
  return {
    binary,
    bytes: Uint8Array.from(binary, (char) => char.charCodeAt(0)),
  };
}

function entries(scope: string) {
  return Array.from({ length: 6 }, (_, index) => ({
    id: `${scope}-${index + 1}`,
    title: `${scope === "formal" ? "正式" : "临时"}样本 ${index + 1}`,
    content: "这段正文在真实详情弹窗呈现。",
    tags: [],
    pending: scope === "temporary" && pending && index === 0,
    custom_fields: { historic: "原字段值" },
    field_schema_snapshot: [
      { key: "historic", label: "已归档字段", kind: "text" },
    ],
  }));
}

let bitmap: ReturnType<typeof makeBitmap> | undefined;
mockIPC(async (command, input) => {
  const request = (
    input as {
      request: {
        command: IndexWorkspaceCommand;
        args: Record<string, unknown>;
      };
    }
  ).request;
  if (command !== "resource_manager_index_command" || !request)
    throw "fixture.unsupported_command";
  const { args } = request;
  calls.push(request);
  const offset = Number(args.offset ?? 0);
  const limit = Number(args.limit ?? 10);
  switch (request.command) {
    case "database_reconnect":
      if (!connected && !reconnectTried) {
        reconnectTried = true;
        throw "resource.index_workspace.busy";
      }
      connected = true;
      return { connected };
    case "database_status":
      if (!connected) throw "resource.index_workspace.worker_unavailable";
      if (waitingForSources)
        return { active: false, methods: [currentMethod], items: [], unresolved: [] };
      if (ocrRecovery)
        return { active: true, methods: [currentMethod], items: ocrRecoveryItems() };
      if (recovery)
        return {
          active: reconciled || freshStarted,
          methods: [currentMethod],
          items: recoveryItems(),
          unresolved: [
            {
              ...hot,
              status: reconciled ? "queued" : "interrupted",
              job_id: "old-hot-01",
            },
            { ...cold, status: "interrupted", job_id: "old-cold-01" },
          ],
        };
      return {
        active: queued,
        methods: [currentMethod],
        items: [
          {
            ...named,
            format: "txt",
            method,
            supported: true,
            reason: null,
            prepare: phase("completed"),
            slice: phase(queued ? "queued" : "completed"),
            has_current_publication: true,
            published_methods: [
              { method, published_at: 1, method_label: "历史分类" },
            ],
          },
          {
            ...material,
            format: "txt",
            method,
            supported: true,
            reason: null,
            prepare: phase("completed"),
            slice: phase("idle"),
            has_current_publication: false,
            published_methods: [],
          },
        ],
      };
    case "database_enqueue":
      queued = true;
      freshStarted = recovery;
      return { accepted: args.items, rejected: [] };
    case "database_cancel":
      queued = false;
      return { accepted: args.items, rejected: [] };
    case "database_reconcile":
      reconciled = true;
      return { accepted: args.items, rejected: [] };
    case "database_settings_load":
      return databaseProfile;
    case "database_settings_save":
      databaseProfile = args.settings;
      return databaseProfile;
    case "database_settings_framework":
      return { sections: [{ id: "slice", text: "固定切片框架" }] };
    case "database_slices": {
      if (args.publication_ref && args.publication_ref !== publication)
        return { status: "publication_changed" };
      const matching = snapshot.filter(
        (row) =>
          (!args.slice_id || row.slice_id === args.slice_id) &&
          (!args.query || row.title.includes(String(args.query))),
      );
      const { page, ...window } = windowOf(matching, offset, limit);
      return {
        status: "ready",
        method,
        publication_ref: publication,
        method_profile: historyProfile,
        ...window,
        slices: page,
      };
    }
    case "database_slice_content": {
      if (args.kind === "images") {
        const { page, ...window } = windowOf(images, offset, 2);
        return {
          status: "ready",
          method,
          publication_ref: publication,
          slice_id: args.slice_id,
          ...window,
          kind: "images",
          images: page,
        };
      }
      return {
        status: "ready",
        method,
        publication_ref: publication,
        slice_id: args.slice_id,
        offset,
        total: 4,
        previous_offset: offset ? 0 : null,
        next_offset: offset ? null : 2,
        kind: "text",
        text: offset ? "测试" : "正文",
      };
    }
    case "database_slice_image": {
      bitmap ??= makeBitmap();
      const digest = Array.from(
        new Uint8Array(await crypto.subtle.digest("SHA-256", bitmap.bytes)),
        (byte) => byte.toString(16).padStart(2, "0"),
      ).join("");
      const total_bytes = bitmap.binary.length;
      const end = Math.min(total_bytes, offset + 256 * 1024);
      return {
        status: "ready",
        method,
        publication_ref: publication,
        slice_id: args.slice_id,
        image_index: 0,
        mime_type: "image/png",
        image: images[0],
        sha256: digest,
        total_bytes,
        offset,
        next_offset: end === total_bytes ? null : end,
        data_base64: btoa(bitmap.binary.slice(offset, end)),
      };
    }
    case "database_collections":
      return {
        collections: [
          { id: "sample-collection", name: "样本逻辑库", member_count: 1 },
        ],
        eligible: [named],
      };
    case "database_collection_detail":
      return {
        id: args.id,
        name: "样本逻辑库",
        members: [{ ...named, available: true }],
      };
    case "database_collection_search_page": {
      const { page, ...window } = windowOf(snapshot, offset, limit);
      return {
        ...window,
        limit,
        truncated: false,
        unavailable_count: 0,
        hits: page.map((row) => ({
          ...named,
          slice_id: row.slice_id,
          title: row.title,
          excerpt: row.summary,
          method,
          publication_ref: publication,
        })),
      };
    }
    case "knowledge_workspace_load":
      return {
        sources: {
          local: {
            ...ready,
            rows: waitingForSources ? [] : [
              {
                id: "fixture-source",
                title: "知识学习材料",
                kind: "txt",
                supported: true,
                has_standard_material: null,
                learned: tasks.length > 0,
              },
              {
                id: "fixture-prepared-source",
                title: "已整理且未切片的知识材料",
                kind: "txt",
                supported: true,
                has_standard_material: true,
                learned: false,
              },
            ],
          },
          external: {
            state: "unavailable",
            reason: "knowledge.source_catalog_unavailable",
            rows: [],
          },
        },
        route: { ...ready, kind: "beichen" },
        temporary: { ...ready, total: 6, pending_count: Number(pending) },
        formal: { ...ready, total: 6 },
        tasks,
      };
    case "knowledge_entries": {
      const {
        page,
        previous_offset: _previous,
        ...window
      } = windowOf(
        entries(String(args.scope)).filter((entry) =>
          entry.title.includes(String(args.query)),
        ),
        offset,
        limit,
      );
      return { ...ready, ...window, entries: page };
    }
    case "knowledge_learning_start":
      if (lateCatalog) return {};
      tasks.push({
        id: "knowledge-learn-1",
        kind: "learn",
        phase: "completed",
        beichen_run_id: "beichen-run-1",
        source_results: [
          { origin: "local", id: "fixture-source", status: "learned" },
        ],
      });
      return { task_id: "knowledge-learn-1", beichen_run_id: "beichen-run-1" };
    case "knowledge_internalize_start":
      tasks.push({
        id: "knowledge-internalized",
        kind: "internalize",
        phase: "completed",
        beichen_run_id: "beichen-run-2",
      });
      pending = false;
      return {
        task_id: "knowledge-internalized",
        beichen_run_id: "beichen-run-2",
      };
    case "knowledge_settings_load":
      return knowledgeProfile;
    case "knowledge_settings_save":
      if (!settingsFailed) {
        settingsFailed = true;
        throw "knowledge.settings_save_unconfirmed";
      }
      knowledgeProfile = args.settings;
      return knowledgeProfile;
    case "knowledge_settings_framework":
      return {
        sections: [
          { id: "learn", text: "固定学习框架" },
          { id: "internalize", text: "固定内化框架" },
        ],
      };
    default:
      throw "fixture.unsupported_command";
  }
});

const knowledge = params.get("view") === "knowledge";
const root = createRoot(document.getElementById("root")!);
function show(version: string | null) {
  root.render(
    <main style={{ minWidth: 0, minHeight: 0 }}>
      <IndexCatalogVersion.Provider value={version}>
        {knowledge ? (
          <ResourceKnowledgePage
            onSettingsDirtyChange={(dirty) => dirtyStates.push(dirty)}
          />
        ) : (
          <ResourceDatabasePage />
        )}
      </IndexCatalogVersion.Provider>
    </main>,
  );
}
Object.assign(fixture, {
  publishCatalog(version: string) {
    waitingForSources = false;
    show(version);
  },
});
show(null);
