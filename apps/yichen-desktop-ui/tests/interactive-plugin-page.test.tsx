import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { test } from "node:test";
import { act, StrictMode } from "react";
import { InteractivePluginPanel, useInteractivePlugins } from "../src/modules/conversation/interactive-plugins.js";
import { createInteractivePluginRuntime, type InteractivePlugin, type InteractivePluginChange,
  type InteractivePluginPageSpec, type InteractivePluginRecord } from "../src/platform/interactive-plugin-runtime.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";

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
const recordId = "a".repeat(32);
const scope = { project_id: "b".repeat(32), conversation_id: "d".repeat(32) };
const opened = (instanceId: string, revision = 0, records: readonly InteractivePluginRecord[] = []) => ({
  plugin_id: plugin.plugin_id, package_digest: plugin.package_digest, instance_id: instanceId, page, revision, records,
});

test("plugin IPC projects only declared page data, validates binding, and defaults older catalog rows", async () => {
  const id = "1".repeat(32);
  const legacy = { ...plugin, has_interactive_page: undefined };
  let response: unknown = { revision: 1, can_manage: true, cleanup_pending: false, plugins: [legacy] };
  const runtime = createInteractivePluginRuntime(async () => response);
  assert.equal((await runtime.catalog()).plugins[0]?.has_interactive_page, false);
  const interactive = runtime.interactive;
  assert.ok(interactive);
  const validRow = { record_id: recordId, collection_id: "items", values: { title: "record", count: 0, done: false, phase: "todo" } };
  response = { ...opened(id, 1, [validRow]), script: "hostile()" };
  const instance = await interactive.open(plugin);
  assert.deepEqual(instance, opened(id, 1, [validRow]));
  response = { ...opened(id), package_digest: "0".repeat(64) };
  await assert.rejects(interactive.open(plugin), { code: "conversation.framework.plugin_response_unconfirmed" });
  response = opened(id, 1, [{ ...validRow, values: { ...validRow.values, done: "false" } }]);
  await assert.rejects(interactive.open(plugin), { code: "conversation.framework.plugin_response_unconfirmed" });
  response = { instance_id: id, revision: 3, records: [] };
  await assert.rejects(interactive.update(instance, { kind: "remove", record_id: recordId }), { code: "conversation.framework.plugin_response_unconfirmed" });
  response = { instance_id: id, ...scope, conversation_id: "0".repeat(32), title: "另一会话", project_title: null };
  await assert.rejects(interactive.session(id, scope), { code: "conversation.framework.plugin_response_unconfirmed" });
});

test("generic creation has its own native command and returns a page with no records or tools", async () => {
  const generic = { ...plugin, plugin_id: `user.local_plugin.${recordId}`, display_name: "Blank" };
  const blank = { ...page, title: "Blank", allow_conversation_context: false, collections: [] };
  const request = { mutation_id: recordId, expected_revision: 0, display_name: "Blank" };
  const runtime = createInteractivePluginRuntime(async (native, protocol, payload) => {
    if (protocol.endsWith(".list")) return { revision: 0, can_manage: true, can_create_generic: true,
      cleanup_pending: false, plugins: [] };
    if (protocol.endsWith(".create.generic")) {
      assert.equal(native, "conversation_framework_plugin_create_generic");
      assert.deepEqual(payload, request);
      return { status: "created", revision: 1, mutation_id: recordId, plugin: generic };
    }
    assert.equal(protocol, "conversation.framework.plugin.interactive.open");
    return { ...opened(recordId), plugin_id: generic.plugin_id, page: blank };
  });
  assert.equal((await runtime.catalog()).can_create_generic, true);
  await runtime.mutate({ action: "create.generic", request });
  const instance = await runtime.interactive!.open(generic);
  assert.deepEqual(instance.page, blank);
  assert.deepEqual(instance.records, []);
});

test("plugin page edits bounded records, does not replay an uncertain save, and drops a late conversation projection", async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://validation.invalid/" });
  const doc = dom.window.document as Document;
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({ window: dom.window, document: doc, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  }
  const { createRoot } = await import("react-dom/client");
  const react = createRoot(doc.getElementById("root")!);
  let revision = 0;
  let records: InteractivePluginRecord[] = [];
  let openCount = 0;
  let selectable = false;
  let selections = 0;
  let sessionRequests = 0;
  let sessionResult: ((value: unknown) => void) | undefined;
  let finishCreate: (() => void) | undefined;
  const closed: string[] = [];
  const writes: unknown[] = [];
  const runtime = createInteractivePluginRuntime(async (native, protocol, request) => {
    const op = protocol.replace("conversation.framework.plugin.", "");
    assert.equal(native, `conversation_framework_plugin_${op.replaceAll(".", "_")}`);
    if (op === "list") return { revision: 1, can_manage: true, cleanup_pending: false, plugins: [plugin] };
    if (op === "interactive.open") {
      assert.deepEqual(request, { plugin_id: plugin.plugin_id, expected_digest: plugin.package_digest });
      openCount += 1;
      return opened(String(openCount).repeat(32), revision, records);
    }
    if (op === "interactive.close") {
      const { instance_id } = request as { instance_id: string };
      assert.deepEqual(request, { instance_id });
      closed.push(instance_id);
      return { instance_id, closed: true };
    }
    if (op === "interactive.update") {
      writes.push(request);
      const { instance_id, expected_revision, change } = request as { instance_id: string; expected_revision: number; change: InteractivePluginChange };
      assert.equal(expected_revision, revision);
      revision += 1;
      if (change.kind === "create") {
        records = [{ record_id: recordId, collection_id: change.collection_id, values: change.values }];
        await new Promise<void>((resolve) => { finishCreate = resolve; });
        return { instance_id, revision, records };
      }
      assert.equal(change.kind, "replace");
      records = [{ record_id: change.record_id, collection_id: "items", values: change.values }];
      throw new DesktopRuntimeError("conversation.framework.plugin_result_unknown", "");
    }
    if (op === "selection.read") {
      selections += 1;
      return { revision: 1, plugin_ids: selectable ? [plugin.plugin_id] : [] };
    }
    if (op === "interactive.session") {
      sessionRequests += 1;
      assert.deepEqual(request, { instance_id: "2".repeat(32), ...scope });
      return new Promise((resolve) => { sessionResult = resolve; });
    }
    throw new Error(`Unexpected command ${protocol}`);
  });
  function Surface({ current = scope }: { current?: typeof scope }) {
    const controller = useInteractivePlugins(runtime, true, "workspace");
    return <><button type="button" onClick={() => controller.open({ kind: "page", pluginId: plugin.plugin_id })}>打开夹具</button>
      <InteractivePluginPanel controller={controller} scope={current} conversationTitle={null} /></>;
  }
  const button = (label: string) => {
    const result = [...doc.querySelectorAll<HTMLButtonElement>("button")].find((item) => (item.getAttribute("aria-label") ?? item.textContent?.trim()) === label);
    assert.ok(result, label);
    return result;
  };
  const input = (label: string) => {
    const result = [...doc.querySelectorAll("label")].find((item) => item.firstChild?.textContent === label)?.querySelector<HTMLInputElement>("input");
    assert.ok(result, label);
    return result;
  };
  const click = (label: string) => act(async () => button(label).click());
  const setInput = (label: string, value: string) => act(async () => {
    const element = input(label);
    Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, "value")?.set?.call(element, value);
    element.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
  });
  try {
    await act(async () => react.render(<StrictMode><Surface /></StrictMode>));
    await click("打开夹具");
    assert.equal(openCount, 1, "StrictMode mounts only one backend instance");
    assert.equal(selections, 0);
    assert.equal(doc.querySelector("iframe"), null);
    await click("关联当前对话");
    assert.equal(selections, 1);
    assert.equal(sessionRequests, 0, "an unselected conversation is never projected");
    await click("新建事项");
    await setInput("标题", "<img src=x>");
    await setInput("数量", "0");
    const select = doc.querySelector<HTMLSelectElement>("form select");
    assert.ok(select);
    await act(async () => {
      select.value = "todo";
      select.dispatchEvent(new dom.window.Event("change", { bubbles: true }));
    });
    await act(async () => {
      const save = button("保存");
      save.click();
      save.click();
    });
    assert.equal(writes.length, 1);
    assert.deepEqual(writes[0], { instance_id: "1".repeat(32), expected_revision: 0, change: {
      kind: "create", collection_id: "items", values: { title: "<img src=x>", count: 0, done: false, phase: "todo" },
    } });
    assert.equal(button("保存中").disabled, true);
    await act(async () => finishCreate?.());
    assert.equal(doc.querySelector("img"), null, "record text never creates DOM elements");
    assert.match(doc.querySelector("dl")?.textContent ?? "", /待处理/u);
    await setInput("筛选记录", "unknown");
    assert.equal(doc.querySelector("dl"), null);
    await setInput("筛选记录", "待处理");
    await click("编辑第 1 条记录");
    await setInput("标题", "durable result");
    await click("保存");
    assert.match(doc.querySelector('[role="alert"]')?.textContent ?? "", /保存结果未确认/u);
    assert.equal(doc.querySelector("form"), null);
    assert.equal(openCount, 1, "no automatic reopen or replay");
    await click("重新打开页面");
    assert.match(doc.querySelector("dl")?.textContent ?? "", /durable result/u);
    assert.equal(writes.length, 2);
    assert.deepEqual(closed, ["1".repeat(32)]);
    selectable = true;
    await click("关联当前对话");
    assert.equal(sessionRequests, 1);
    await act(async () => react.render(<StrictMode><Surface current={{ ...scope, conversation_id: "e".repeat(32) }} /></StrictMode>));
    await act(async () => sessionResult?.({ instance_id: "2".repeat(32), ...scope, title: "陈旧会话投影", project_title: null }));
    assert.doesNotMatch(doc.body.textContent ?? "", /陈旧会话投影/u);
    assert.equal(sessionRequests, 1);
    assert.match(doc.querySelector("dl")?.textContent ?? "", /durable result/u);
    await click("返回对话");
    assert.deepEqual(closed, ["1".repeat(32), "2".repeat(32)]);
  } finally {
    await act(async () => react.unmount());
    dom.window.close();
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
  }
});
