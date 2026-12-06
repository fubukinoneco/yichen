import assert from "node:assert/strict";
import { test } from "node:test";
import { createInteractivePluginRuntime, type InteractivePlugin, type InteractivePluginPageContribution,
  type InteractivePluginPageSpec, type InteractivePluginRecord } from "../src/platform/interactive-plugin-runtime.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import { installedComponentRelations } from "../src/components/component-activation-settings.js";
import { checkedInteractiveEventPage } from "../src/platform/interactive-conversation-runtime.js";
import { emptyInteractiveTranscript, mergeInteractiveEvents } from "../src/modules/conversation/interactive-transcript.js";

const plugin: InteractivePlugin = {
  plugin_id: "fixture.records", version: "1", package_digest: "c".repeat(64), display_name: "插件记录", description: "",
  has_page: true, has_interactive_page: true, enabled: true, skill_count: 0, conversation_contribution_count: 0,
  tool_package_count: 0, mcp_count: 0, tool_packages_state: "not_declared", mcp_state: "not_declared",
};
const page: InteractivePluginPageSpec = {
  schema_id: "yichen.llm_workbench.plugin-page.v1", title: "工作记录", description: "",
  allow_conversation_context: true, collections: [{ id: "items", title: "工作项", item_label: "事项", fields: [
    { id: "title", label: "标题", kind: "text", required: true, options: [] },
    { id: "count", label: "数量", kind: "number", required: true, options: [] },
    { id: "done", label: "已完成", kind: "checkbox", required: true, options: [] },
    { id: "phase", label: "阶段", kind: "select", required: true, options: [{ value: "todo", label: "待处理" }] },
    { id: "constructor", label: "可选说明", kind: "textarea", required: false, options: [] },
  ] }],
};
const instanceId = "1".repeat(32);
const recordId = "a".repeat(32);
const scope = { project_id: "b".repeat(32), conversation_id: "d".repeat(32) };
const error = { code: "conversation.framework.plugin_response_unconfirmed" };
const change = { kind: "remove" as const, record_id: recordId };
const opened = (revision = 0, records: readonly InteractivePluginRecord[] = []) => ({
  plugin_id: plugin.plugin_id, package_digest: plugin.package_digest, instance_id: instanceId, page, revision, records,
});
const catalog = (row: unknown) => ({ revision: 1, can_manage: true, cleanup_pending: false, plugins: [row] });
function contribution(page_id = "records.settings-v2"): InteractivePluginPageContribution {
  return { page_id, slot: "plugin_settings", name: "工作记录", required_features: ["plugin.use"], dependency_ids: ["storage"],
    presentation_kind: "declarative", effective_state: "available", effective_reason: null };
}
function extension() {
  return { ...plugin, extension_api_version: 1 as const, data_schema_version: 2, compatible_host_versions: ["1"],
    requested_features: ["plugin.use"], dependencies: [{ dependency_id: "storage", kind: "plugin" as "plugin" | "component",
      ref_id: "fixture.storage", version: null as string | null }],
    pages: [{ ...contribution(), required_features: ["plugin.use"], dependency_ids: ["storage"] }],
    effective_state: "available" as InteractivePluginPageContribution["effective_state"], effective_reason: null as string | null };
}
function fakeInvoke(handler: (protocol: string, request: unknown) => unknown | Promise<unknown>) {
  const calls: { protocol: string; request: unknown }[] = [];
  const runtime = createInteractivePluginRuntime(async (native, protocol, request) => {
    assert.equal(native, protocol.replaceAll(".", "_"));
    calls.push({ protocol, request });
    return handler(protocol, request);
  });
  const interactive = runtime.interactive;
  assert.ok(interactive);
  return { runtime, interactive, calls };
}

test("legacy rows and default/explicit legacy page operations retain their exact wire and result shapes", async () => {
  let response: unknown = catalog({ ...plugin, has_interactive_page: undefined });
  const { runtime, interactive, calls } = fakeInvoke(() => response);
  assert.deepEqual((await runtime.catalog()).plugins, [{ ...plugin, has_interactive_page: false }]);
  response = { ...opened(), script: "hostile()" };
  const instance = await interactive.open(plugin);
  assert.deepEqual(instance, opened());
  assert.deepEqual(await interactive.open(plugin, "legacy"), opened());
  for (const call of calls.slice(1)) assert.deepEqual(call.request, { plugin_id: plugin.plugin_id, expected_digest: plugin.package_digest });
  response = { instance_id: instanceId, revision: 1, records: [] };
  assert.deepEqual(await interactive.update(instance, change), response);
  assert.deepEqual(calls.at(-1)?.request, { instance_id: instanceId, expected_revision: 0, change });
  response = { instance_id: instanceId, ...scope, title: "会话", project_title: null };
  assert.deepEqual(await interactive.session(instanceId, scope), response);
  assert.deepEqual(calls.at(-1)?.request, { instance_id: instanceId, ...scope });
  response = { ...opened(), page_id: "another.page" };
  await assert.rejects(interactive.open(plugin), error);
  response = { instance_id: instanceId, revision: 1, records: [], page_id: "another.page" };
  await assert.rejects(interactive.update(instance, change), error);
});

test("extension metadata and legacy corruption blockers survive catalog and preview without granting permissions or sharing DTO ownership", async () => {
  const row = extension();
  row.effective_state = "blocked";
  row.effective_reason = "dependency_unavailable";
  row.pages[0]!.effective_state = "blocked";
  row.pages[0]!.effective_reason = "dependency_unavailable";
  row.pages.push({ ...contribution("component.page"), slot: "workbench_plugin", presentation_kind: "component",
    component_id: "fixture.component", required_features: [], dependency_ids: [] });
  const expected = structuredClone(row);
  let response: unknown = catalog({ ...row, permission_granted: true, execute: "hostile()" });
  const { runtime } = fakeInvoke(() => response);
  const parsed = (await runtime.catalog()).plugins[0]!;
  assert.deepEqual(parsed, expected);
  response = { request_id: "2".repeat(32), preview_id: "3".repeat(32), revision: 1,
    status: "selected", plugin: { ...row, enabled: false } };
  const preview = await runtime.preview("2".repeat(32));
  assert.equal(preview.status, "selected");
  assert.deepEqual(preview.plugin, { ...expected, enabled: false });
  row.compatible_host_versions.push("2");
  row.requested_features.push("tool.execute");
  row.dependencies[0]!.ref_id = "changed.plugin";
  row.pages[0]!.name = "changed";
  row.pages[0]!.required_features.push("tool.execute");
  row.pages[0]!.dependency_ids.push("changed");
  assert.deepEqual(parsed, expected);
  response = catalog({ ...plugin, effective_state: "blocked", effective_reason: "plugin_package_unavailable" });
  assert.deepEqual((await runtime.catalog()).plugins, [{ ...plugin, effective_state: "blocked", effective_reason: "plugin_package_unavailable" }]);
});

test("catalog install and removal require the exact change; reconciliation only reads the original receipt", async () => {
  const revision = 4;
  const installed = { ...plugin, enabled: false };
  const install = { action: "import.commit", pluginId: plugin.plugin_id, packageDigest: plugin.package_digest,
    request: { mutation_id: "4".repeat(32), expected_revision: revision, preview_id: "5".repeat(32) } } as const;
  const remove = { action: "remove", request: { mutation_id: "6".repeat(32), expected_revision: revision,
    plugin_id: plugin.plugin_id, confirm_internal_only: true } } as const;
  for (const operation of [install, remove]) {
    const valid = { mutation_id: operation.request.mutation_id, revision: revision + 1,
      status: operation.action === "import.commit" ? "installed" : "removed",
      plugin: operation.action === "import.commit" ? installed : null };
    const invalid = [{ ...valid, revision }, { ...valid, revision: revision + 2 },
      ...(operation.action === "import.commit" ? [
        { ...valid, plugin: { ...installed, plugin_id: "fixture.other" } },
        { ...valid, plugin: { ...installed, package_digest: "9".repeat(64) } },
        { ...valid, plugin: { ...installed, enabled: true } },
      ] : [])];
    for (const echo of invalid) {
      const { runtime, calls } = fakeInvoke((protocol) => protocol.endsWith(".mutation.receipt") ? { status: "unknown" } : echo);
      let changes = 0;
      runtime.subscribeCatalog!(() => { changes++; });
      await assert.rejects(runtime.mutate(operation), error);
      assert.equal(await runtime.readMutationReceipt!(operation), "unknown");
      assert.equal(changes, 0);
      assert.deepEqual(calls, [
        { protocol: `conversation.framework.plugin.${operation.action}`, request: operation.request },
        { protocol: "conversation.framework.plugin.mutation.receipt", request: { operation: operation.action, request: operation.request } },
      ]);
    }
    const { runtime, calls } = fakeInvoke(() => valid);
    let changes = 0;
    runtime.subscribeCatalog!(() => { changes++; });
    await runtime.mutate(operation);
    assert.equal(changes, 1);
    assert.deepEqual(calls.at(-1)?.request, operation.request);
  }
});

test("an already selected or enabled plugin can have a confirmed unchanged revision", async () => {
  const base = { mutation_id: "7".repeat(32), expected_revision: 3 };
  let response: unknown = { mutation_id: base.mutation_id, revision: 3, status: "enabled", plugin };
  const { runtime } = fakeInvoke(() => response);
  await runtime.mutate({ action: "enable", request: { ...base, plugin_id: plugin.plugin_id, enabled: true } });
  response = { mutation_id: base.mutation_id, revision: 3, plugin_ids: [plugin.plugin_id] };
  await runtime.mutate({ action: "selection.update", request: { ...base, ...scope, plugin_ids: [plugin.plugin_id] } });
});

test("component settings link actual installed projection and dependency separately without granting either", async () => {
  const row = extension();
  row.pages.push({ ...contribution("component.page"), slot: "workbench_plugin", presentation_kind: "component",
    component_id: "fixture.component", required_features: [], dependency_ids: [],
    effective_state: "blocked", effective_reason: "plugin_component_adapter_unavailable" });
  row.dependencies = [{ dependency_id: "component", kind: "component", ref_id: "fixture.requirement", version: null }];
  let response = catalog(row);
  const { runtime } = fakeInvoke(() => response);
  const installed = (await runtime.catalog()).plugins;
  assert.deepEqual(installedComponentRelations("fixture.component", installed), [
    { id: row.plugin_id, name: row.display_name, projection: true, state: "blocked" },
  ]);
  assert.deepEqual(installedComponentRelations("fixture.requirement", installed), [
    { id: row.plugin_id, name: row.display_name, projection: false, state: "available" },
  ]);
  assert.deepEqual(installedComponentRelations("another.component", installed), []);
  response = catalog({ ...row, pages: [{ ...contribution(), component_id: "fixture.component" }] });
  await assert.rejects(runtime.catalog(), error);
});

test("malformed, oversized, duplicate, and incomplete extension metadata is unconfirmed", async () => {
  const row = extension();
  const p = contribution();
  const ids = (count: number) => Array.from({ length: count }, (_, index) => `id${index}`);
  const bad: readonly [string, unknown][] = [
    ["unsupported API", { ...row, extension_api_version: 2 }],
    ["partial metadata", { ...plugin, pages: [] }],
    ["missing pages", { ...row, pages: undefined }],
    ["nonpositive schema", { ...row, data_schema_version: 0 }],
    ["unsafe schema", { ...row, data_schema_version: Number.MAX_SAFE_INTEGER + 1 }],
    ["too many host versions", { ...row, compatible_host_versions: ids(17) }],
    ["duplicate versions", { ...row, compatible_host_versions: ["1", "1"] }],
    ["long version", { ...row, compatible_host_versions: ["v".repeat(65)] }],
    ["too many features", { ...row, requested_features: ids(33) }],
    ["duplicate features", { ...row, requested_features: ["plugin.use", "plugin.use"] }],
    ["too many dependencies", { ...row, dependencies: ids(33).map((dependency_id) => ({ ...row.dependencies[0], dependency_id })) }],
    ["duplicate dependencies", { ...row, dependencies: [row.dependencies[0], row.dependencies[0]] }],
    ["dependency enum", { ...row, dependencies: [{ ...row.dependencies[0], kind: "execute" }] }],
    ["dependency version", { ...row, dependencies: [{ ...row.dependencies[0], version: "v".repeat(65) }] }],
    ["too many pages", { ...row, pages: ids(17).map(contribution) }],
    ["duplicate pages", { ...row, pages: [p, p] }],
    ["long page ID", { ...row, pages: [{ ...p, page_id: "p".repeat(129) }] }],
    ["page slot enum", { ...row, pages: [{ ...p, slot: "arbitrary" }] }],
    ["presentation enum", { ...row, pages: [{ ...p, presentation_kind: "javascript" }] }],
    ["required page name", { ...row, pages: [{ ...p, name: undefined }] }],
    ["required page features", { ...row, pages: [{ ...p, required_features: undefined }] }],
    ["required page dependencies", { ...row, pages: [{ ...p, dependency_ids: undefined }] }],
    ["oversized page requirements", { ...row, pages: [{ ...p, required_features: ids(33) }] }],
    ["duplicate page references", { ...row, pages: [{ ...p, dependency_ids: ["storage", "storage"] }] }],
    ["required page effective fields", { ...row, pages: [{ ...p, effective_reason: undefined }] }],
    ["required plugin effective fields", { ...row, effective_state: undefined }],
    ["effective enum", { ...row, effective_state: "unknown" }],
    ["lost blocker", { ...row, effective_state: "blocked", effective_reason: null }],
    ["inconsistent availability", { ...row, effective_reason: "blocked" }],
    ["unbounded blocker", { ...row, effective_state: "blocked", effective_reason: "x".repeat(1025) }],
    ["partial legacy blocker", { ...plugin, effective_state: "blocked" }],
  ];
  for (const [label, value] of bad) {
    const { runtime, calls } = fakeInvoke(() => catalog(value));
    await assert.rejects(runtime.catalog(), error, label);
    assert.equal(calls.length, 1, label);
  }
  const boundary = { ...row, plugin_id: "p".repeat(128), version: "v".repeat(64), requested_features: ids(32),
    compatible_host_versions: ids(16), dependencies: ids(32).map((dependency_id) => ({
      ...row.dependencies[0]!, dependency_id, ref_id: "r".repeat(128), version: "v".repeat(64) })),
    pages: ids(16).map((page_id) => ({ ...contribution(page_id), required_features: ids(32), dependency_ids: ids(32) })) };
  boundary.pages[0]!.page_id = "p".repeat(128);
  const { runtime } = fakeInvoke(() => catalog(boundary));
  assert.deepEqual((await runtime.catalog()).plugins, [boundary]);
});

test("nonlegacy page opens and handle-only updates require exact page and instance echoes", async () => {
  const row = extension();
  const pageId = "p".repeat(128);
  row.pages[0]!.page_id = pageId;
  let response: unknown = { ...opened(), page_id: pageId };
  const { interactive, calls } = fakeInvoke(() => response);
  const instance = await interactive.open(row, pageId);
  assert.deepEqual(instance, response);
  assert.deepEqual(calls[0]?.request, { plugin_id: plugin.plugin_id, expected_digest: plugin.package_digest, page_id: pageId });
  response = { instance_id: instanceId, page_id: pageId, revision: 1, records: [] };
  assert.deepEqual(await interactive.update(instance, change), response);
  assert.deepEqual(calls.at(-1)?.request, { instance_id: instanceId, expected_revision: 0, change });
  for (const echo of [undefined, "legacy", "other.page", 1]) {
    response = { ...opened(), page_id: echo };
    const before = calls.length;
    await assert.rejects(interactive.open(row, pageId), error);
    assert.equal(calls.length, before + 1);
    response = { instance_id: instanceId, page_id: echo, revision: 1, records: [] };
    await assert.rejects(interactive.update(instance, change), error);
    assert.equal(calls.length, before + 2);
    assert.deepEqual(calls.at(-1)?.request, { instance_id: instanceId, expected_revision: 0, change });
  }
  response = { instance_id: "9".repeat(32), page_id: pageId, revision: 1, records: [] };
  await assert.rejects(interactive.update(instance, change), error);
  response = { instance_id: instanceId, page_id: pageId, revision: 2, records: [] };
  await assert.rejects(interactive.update(instance, change), error);
  response = { instance_id: instanceId, page_id: pageId, revision: 1, records: [{ record_id: recordId, collection_id: "missing", values: {} }] };
  await assert.rejects(interactive.update(instance, change), error);
  response = { instance_id: instanceId, page_id: pageId, ...scope, title: "会话", project_title: null };
  assert.deepEqual(await interactive.session(instanceId, scope), { instance_id: instanceId, ...scope, title: "会话", project_title: null });
  assert.deepEqual(calls.at(-1)?.request, { instance_id: instanceId, ...scope });
  response = { instance_id: instanceId, page_id: pageId, ...scope, conversation_id: "0".repeat(32), title: "会话", project_title: null };
  await assert.rejects(interactive.session(instanceId, scope), error);
  const before = calls.length;
  await assert.rejects(interactive.open(row, "invalid/page"), error);
  assert.equal(calls.length, before);
});

test("lifecycle notices remain independent rows and malformed notices do not suppress the core event", () => {
  const turn = { turn_id: "1".repeat(32), turn_epoch: "2".repeat(32) };
  const note = { plugin_id: plugin.plugin_id, plugin_version: "1", package_digest: plugin.package_digest,
    hook_id: "completed", label: "通知 & 记录" };
  const events = [
    { version: 1, sequence: 1, event_id: "3".repeat(32), kind: "tool.state",
      payload: { ...turn, state: "denied", reason_code: "plugin_policy_denied",
        effect_id: "4".repeat(32), descriptor_ref: "tool.test", plugin_notices: [note] } },
    { version: 1, sequence: 2, event_id: "5".repeat(32), kind: "turn.state",
      payload: { ...turn, state: "completed", plugin_notices: [note, { ...note, hook_id: "bad", label: "<script>" }] } },
  ];
  const parsed = checkedInteractiveEventPage({ events, next_sequence: 2, has_more: false, tail_incomplete: false }, 0, 3);
  assert.deepEqual(parsed.events.map((item) => "pluginNotices" in item ? item.pluginNotices : null), [null, [note]]);
  const transcript = mergeInteractiveEvents(emptyInteractiveTranscript(), parsed);
  assert.deepEqual(transcript.rows.map((row) => row.kind), ["tool", "plugin_notice"]);
  assert.deepEqual(mergeInteractiveEvents(transcript, parsed).rows, transcript.rows);
});

test("blocked declarations cannot bypass backend authority, and uncertain mutations are never replayed", async () => {
  const row = extension();
  row.effective_state = "blocked";
  row.effective_reason = "feature_unavailable";
  row.pages[0]!.effective_state = "blocked";
  row.pages[0]!.effective_reason = "feature_unavailable";
  const denied = new DesktopRuntimeError("conversation.framework.plugin_access_denied", "");
  const blocked = fakeInvoke((_protocol, request) => {
    assert.deepEqual(request, { plugin_id: row.plugin_id, expected_digest: row.package_digest, page_id: row.pages[0]!.page_id });
    throw denied;
  });
  await assert.rejects(blocked.interactive.open(row, row.pages[0]!.page_id), (cause: unknown) => cause === denied);
  assert.equal(blocked.calls.length, 1);
  const unknown = new DesktopRuntimeError("conversation.framework.plugin_result_unknown", "");
  let response: unknown = { ...opened(), page_id: row.pages[0]!.page_id };
  let loseWrite = false;
  const { runtime, interactive, calls } = fakeInvoke(() => { if (loseWrite) throw unknown; return response; });
  const instance = await interactive.open(row, row.pages[0]!.page_id);
  loseWrite = true;
  await assert.rejects(interactive.update(instance, change), (cause: unknown) => cause === unknown);
  assert.equal(calls.length, 2);
  loseWrite = false;
  response = { status: "unknown" };
  await assert.rejects(interactive.update(instance, change), error);
  assert.equal(calls.length, 3);
  response = { mutation_id: "4".repeat(32), revision: 2, status: "enabled",
    plugin: { ...row, pages: [row.pages[0], row.pages[0]] } };
  await assert.rejects(runtime.mutate({ action: "enable", request: {
    mutation_id: "4".repeat(32), expected_revision: 1, plugin_id: row.plugin_id, enabled: true,
  } }), error);
  assert.equal(calls.length, 4);
});

test("page records and value dictionaries are owned copies, including constructor keys and required own properties", async () => {
  const values = { title: "original", count: 0, done: false, phase: "todo", constructor: "literal" };
  const sourcePage = structuredClone(page);
  const sourceRecord = { record_id: recordId, collection_id: "items", values };
  let response: unknown = { ...opened(0, [sourceRecord]), page: sourcePage };
  const { interactive } = fakeInvoke(() => response);
  const instance = await interactive.open(plugin);
  assert.notEqual(instance.page, sourcePage);
  assert.notEqual(instance.records[0]!.values, values);
  assert.equal(Object.hasOwn(instance.records[0]!.values, "constructor"), true);
  assert.equal(instance.records[0]!.values.constructor, "literal");
  values.title = "changed";
  sourcePage.collections[0]!.fields[3]!.options[0]!.label;
  assert.equal(instance.records[0]!.values.title, "original");
  assert.notEqual(instance.page.collections[0]!.fields[3]!.options, sourcePage.collections[0]!.fields[3]!.options);
  const updateValues = { ...values };
  response = { instance_id: instanceId, revision: 1, records: [{ ...sourceRecord, values: updateValues }] };
  const data = await interactive.update(instance, change);
  updateValues.title = "changed again";
  assert.equal(data.records[0]!.values.title, "changed");
  const inherited = Object.assign(Object.create({ title: "inherited" }), { count: 0, done: false, phase: "todo" });
  response = opened(0, [{ ...sourceRecord, values: inherited }]);
  await assert.rejects(interactive.open(plugin), error);
});

