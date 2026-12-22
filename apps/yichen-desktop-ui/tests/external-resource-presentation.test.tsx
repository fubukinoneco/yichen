import assert from "node:assert/strict";
import test from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { renderToStaticMarkup } from "react-dom/server";
import type { ExternalIndexV2Entry } from "../../../.tmp/yichen-contracts/index.js";
import { ExternalPageControls, externalSourceIdentity, sourceLabel } from "../src/components/resources/external-index-view.js";
import { externalUserContentForSave } from "../src/components/resources/external-resource-details.js";
import {
  EXTERNAL_OVERVIEW_COLUMNS,
  ExternalResourceOverviewTable,
} from "../src/components/resources/external-resource-tables.js";
import { parseResourceColumns } from "../src/components/resources/resource-table-columns.js";
import { resourceManagerRuntime } from "../src/platform/resource-manager-runtime.js";

test("external overview offers exactly seven approved columns and comments start hidden", () => {
  assert.deepEqual(
    EXTERNAL_OVERVIEW_COLUMNS.map((column) => column.id),
    ["package", "icon", "name", "source", "description", "comments", "view"],
  );
  assert.deepEqual(parseResourceColumns(null, EXTERNAL_OVERVIEW_COLUMNS), [
    "package",
    "icon",
    "name",
    "source",
    "description",
    "view",
  ]);
  const markup = renderToStaticMarkup(<ExternalResourceOverviewTable />);
  assert.match(markup, /显示字段/);
  assert.doesNotMatch(markup, /手动刷新|导入来源|校准过期|重新索引/);
  assert.match(markup, /external-projection__cell--view/);
  assert.doesNotMatch(markup, /<th[^>]*external-projection__cell--comments/);
  assert.doesNotMatch(markup, /<th[^>]*>作者|<th[^>]*>是否已建数据库/);
});

test("column selection preserves an explicit empty set and filters obsolete fields", () => {
  assert.deepEqual(parseResourceColumns("[]", EXTERNAL_OVERVIEW_COLUMNS), []);
  assert.deepEqual(
    parseResourceColumns(
      '["source","obsolete","source"]',
      EXTERNAL_OVERVIEW_COLUMNS,
    ),
    ["source"],
  );
  assert.deepEqual(
    parseResourceColumns("not json", EXTERNAL_OVERVIEW_COLUMNS),
    parseResourceColumns(null, EXTERNAL_OVERVIEW_COLUMNS),
  );
  assert.deepEqual(
    parseResourceColumns('{"name":true}', EXTERNAL_OVERVIEW_COLUMNS),
    parseResourceColumns(null, EXTERNAL_OVERVIEW_COLUMNS),
  );
});

test("external overview distinguishes source identity from a local grouping and unknown provider", () => {
  assert.deepEqual(externalSourceIdentity({ role: "package", remote_id: "local:group" }), { kind: "local" });
  assert.deepEqual(externalSourceIdentity({ role: "item", remote_id: "" }), { kind: "missing" });
  assert.deepEqual(externalSourceIdentity({ role: "item", remote_id: "song-17" }), { kind: "source", value: "song-17" });
  assert.equal(sourceLabel({ module_id: "netmusic_music", remote_provider: null } as ExternalIndexV2Entry), "网络音乐 · 平台未记录");
  assert.equal(sourceLabel({ module_id: "netmusic_music", remote_provider: "netease" } as ExternalIndexV2Entry), "网络音乐 · 网易云音乐");
});

test("external page read failure does not report zero results or disable the previous page", () => {
  const html = renderToStaticMarkup(
    <ExternalPageControls pageNumber={2} entryCount={0} totalCount={0} hasPrevious={true}
      hasNext={false} loading={false} error="不可用" onPrevious={() => undefined} onNext={() => undefined} />,
  );
  assert.match(html, /第 2 页 · 未取得结果/);
  assert.doesNotMatch(html, /本页 0 项|共 0 项/);
  assert.doesNotMatch(html, /disabled=""[^>]*>上一页/);
  assert.match(html, /disabled=""[^>]*>下一页/);
});

test("external save preserves inherited source values until the user explicitly edits", () => {
  const entry = {
    user_content: {
      author: null,
      description: null,
      comments: "existing note",
    },
  } as ExternalIndexV2Entry;
  const draft = {
    name: "song",
    author: "platform author",
    description: "platform description",
    comments: "new note",
  };
  assert.deepEqual(
    externalUserContentForSave(entry, draft, new Set(["comments"])),
    {
      author: null,
      description: null,
      comments: "new note",
    },
  );
  assert.deepEqual(
    externalUserContentForSave(
      entry,
      { ...draft, description: "" },
      new Set(["description"]),
    ),
    {
      author: null,
      description: "",
      comments: "existing note",
    },
  );
});

test("detail and metadata runtime calls preserve identities and CAS revisions", async () => {
  const previousWindow = globalThis.window;
  Object.defineProperty(globalThis, "window", {
    value: globalThis,
    configurable: true,
  });
  const seen: Array<{ command: string; operation: unknown; payload: unknown }> =
    [];
  mockIPC((command, input) => {
    const request = (input as { request: Record<string, unknown> }).request;
    seen.push({
      command,
      operation: request.command,
      payload: request.payload,
    });
    return {
      protocol_version: request.protocol_version,
      trace: request.trace,
      command_id: request.command_id,
      outcome: { status: "succeeded", data: {} },
    };
  });
  try {
    await resourceManagerRuntime.externalV2GetDetail({
      module_id: "bilibili",
      module_resource_id: 42,
    });
    await resourceManagerRuntime.externalV2Update({
      module_id: "bilibili",
      module_resource_id: 42,
      expected_row_revision: 7,
      user_display_name: null,
      user_content: { author: null, description: "", comments: "manual" },
    });
    await resourceManagerRuntime.getLocalDetail({ entry_id: "entry-1" });
    assert.deepEqual(seen, [
      {
        command: "resource_manager_external_v2_get_detail",
        operation: "resource.manager_external_v2_get_detail",
        payload: { module_id: "bilibili", module_resource_id: 42 },
      },
      {
        command: "resource_manager_external_v2_update",
        operation: "resource.manager_external_v2_update",
        payload: {
          module_id: "bilibili",
          module_resource_id: 42,
          expected_row_revision: 7,
          user_display_name: null,
          user_content: { author: null, description: "", comments: "manual" },
        },
      },
      {
        command: "resource_manager_local_detail_get",
        operation: "resource.manager_local_detail_get",
        payload: { entry_id: "entry-1" },
      },
    ]);
  } finally {
    clearMocks();
    Object.defineProperty(globalThis, "window", {
      value: previousWindow,
      configurable: true,
    });
  }
});

test("external initial reads, list reload, and explicit import use distinct native operations", async () => {
  const previousWindow = globalThis.window;
  Object.defineProperty(globalThis, "window", {
    value: globalThis,
    configurable: true,
  });
  const seen: Array<{ command: string; operation: unknown; payload: unknown }> =
    [];
  mockIPC((command, input) => {
    const request = (input as { request: Record<string, unknown> }).request;
    seen.push({
      command,
      operation: request.command,
      payload: request.payload,
    });
    return {
      protocol_version: request.protocol_version,
      trace: request.trace,
      command_id: request.command_id,
      outcome: { status: "succeeded", data: {} },
    };
  });
  try {
    await resourceManagerRuntime.externalV2Catalog();
    await resourceManagerRuntime.externalV2List({
      module_id: null,
      remote_provider: null,
      parent_module_resource_id: null,
      after_module_resource_id: null,
      query: null,
      include_total: true,
      limit: 100,
    });
    await resourceManagerRuntime.externalV2ImportSources({
      module_id: "netmusic_music",
      provider: "netease",
    });
    await resourceManagerRuntime.externalV2Rebuild?.({ module_id: "bilibili" });

    assert.deepEqual(seen, [
      {
        command: "resource_manager_external_v2_catalog",
        operation: "resource.manager_external_v2_catalog",
        payload: {},
      },
      {
        command: "resource_manager_external_v2_list",
        operation: "resource.manager_external_v2_list",
        payload: {
          module_id: null,
          remote_provider: null,
          parent_module_resource_id: null,
          after_module_resource_id: null,
          query: null,
          include_total: true,
          limit: 100,
        },
      },
      {
        command: "resource_manager_external_v2_import_sources",
        operation: "resource.manager_external_v2_import_sources",
        payload: {
          module_id: "netmusic_music",
          provider: "netease",
        },
      },
      {
        command: "resource_manager_external_v2_rebuild",
        operation: "resource.manager_external_v2_rebuild",
        payload: { module_id: "bilibili" },
      },
    ]);
  } finally {
    clearMocks();
    Object.defineProperty(globalThis, "window", {
      value: previousWindow,
      configurable: true,
    });
  }
});
