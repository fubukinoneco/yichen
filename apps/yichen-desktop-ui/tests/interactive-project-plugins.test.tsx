import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { test } from "node:test";
import { act } from "react";
import { InteractiveConversationProvider, InteractiveWorkbenchPage, InteractiveWorkbenchSidebar } from "../src/modules/conversation/interactive-workbench.js";
import { ProjectPluginCreate } from "../src/modules/conversation/project-plugin-create.js";
import { createInteractiveConversationRuntime } from "../src/platform/interactive-conversation-runtime.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";

async function openPluginDom() {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://validation.invalid/", pretendToBeVisual: true });
  const doc = dom.window.document as Document;
  Object.defineProperties(dom.window.HTMLDialogElement.prototype, {
    showModal: { configurable: true, value(this: HTMLDialogElement) { this.open = true; } },
    close: { configurable: true, value(this: HTMLDialogElement) { this.open = false; } },
  });
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({ window: dom.window, document: doc, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  }
  const { createRoot } = await import("react-dom/client");
  const react = createRoot(doc.getElementById("root")!);
  const button = (label: string, area: ParentNode = doc) => [...area.querySelectorAll<HTMLButtonElement>("button")].find((entry) =>
    (entry.getAttribute("aria-label") ?? entry.textContent?.trim()) === label);
  const click = async (label: string, area: ParentNode = doc) => {
    const target = button(label, area); assert.ok(target, label);
    await act(async () => target.click());
  };
  const input = async (target: HTMLInputElement | HTMLTextAreaElement, value: string) => {
    const prototype = target.tagName === "INPUT" ? dom.window.HTMLInputElement.prototype : dom.window.HTMLTextAreaElement.prototype;
    Object.getOwnPropertyDescriptor(prototype, "value")?.set?.call(target, value);
    await act(async () => target.dispatchEvent(new dom.window.Event("input", { bubbles: true })));
  };
  const cleanup = async () => {
    await act(async () => react.unmount());
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
    dom.window.close();
  };
  return { dom, doc, react, button, click, input, cleanup };
}

test("project creation unlocks proven folder refusals but retries an unknown result unchanged", async () => {
  const { dom, doc, react, button, click, input, cleanup } = await openPluginDom();
  let picks = 0;
  const creates: Record<string, unknown>[] = [];
  const runtime = createInteractiveConversationRuntime(async (_command, operation, payload) => {
    const request = payload as Record<string, unknown>;
    if (operation === "conversation.framework.project.directory.select") {
      picks += 1;
      return { request_id: request.request_id, status: "selected", directory_selection_ref: String(picks).padStart(32, "0"),
        display_path: `I:\\picked-${picks}` };
    }
    assert.equal(operation, "conversation.framework.project.plugin.create");
    const reason = ["directory_selection_stale", "project_directory_capacity_invalid"][creates.length] ?? "storage_result_unknown";
    creates.push(request);
    throw new DesktopRuntimeError(`conversation.framework.${reason}`, "");
  }, { nativeProjectPlugins: true });
  try {
    await act(async () => react.render(<ProjectPluginCreate runtime={runtime} onCreated={() => assert.fail()} onClose={() => assert.fail()} />));
    const dialog = doc.querySelector("dialog"); assert.ok(dialog?.open);
    const name = dialog.querySelector("input")!, purpose = dialog.querySelector("textarea")!;
    const error = () => dialog.querySelector('[role="alert"]')?.textContent ?? "";
    const pick = async () => {
      await click("添加文件夹", dialog);
      const select = [...dialog.querySelectorAll("select")].at(-1); assert.ok(select);
      await act(async () => { select.value = "read"; select.dispatchEvent(new dom.window.Event("change", { bubbles: true })); });
    };
    await input(name, "Project title");
    await input(purpose, "Project purpose");
    await pick();
    await click("创建", dialog);
    assert.match(error(), /重新选择/u);
    assert.equal(name.disabled, false);
    assert.equal(name.value, "Project title");
    assert.equal(purpose.value, "Project purpose");
    assert.equal(dialog.querySelector("select"), null);

    await pick();
    await pick();
    await click("创建", dialog);
    assert.match(error(), /路径总长度/u);
    assert.equal(name.disabled, false);
    assert.deepEqual([...dialog.querySelectorAll("select")].map((select) => select.value), ["read", "read"]);
    await click("移除 I:\\picked-3", dialog);
    await click("创建", dialog);
    assert.equal(new Set(creates.map((request) => request.mutation_id)).size, 3);
    assert.deepEqual(creates[2]?.directory_selections, { ["2".padStart(32, "0")]: "read" });
    assert.match(error(), /未能确认创建结果/u);
    assert.equal(name.disabled, true);
    assert.equal(button("添加文件夹", dialog)?.disabled, true);
    await click("核对原请求", dialog);
    assert.equal(creates.length, 4);
    assert.deepEqual(creates[3], creates[2]);
  } finally {
    await cleanup();
  }
});

test("native root plugin conversion confirms original request and keeps its project tree", async () => {
  const { dom, doc, react, button, click, input, cleanup } = await openPluginDom();
  const projectId = "a".repeat(32);
  const childId = "c".repeat(32);
  const grant = "b".repeat(32);
  const selection = "f".repeat(32);
  const pluginId = "d".repeat(32);
  const scope = { project_id: childId, conversation_id: "e".repeat(32) };
  const modelRef = "fixture:project-chat";
  const oldTurn = { turn_id: "1".repeat(32), turn_epoch: "2".repeat(32) };
  const nextTurn = { turn_id: "3".repeat(32), turn_epoch: "4".repeat(32) };
  const events: unknown[] = [];
  const append = (kind: string, payload: Record<string, unknown>) => {
    const sequence = events.length + 1;
    events.push({ kind, payload, sequence, version: 1, event_id: sequence.toString(16).padStart(32, "0") });
  };
  const complete = (turn: typeof oldTurn, userItem: string, input: string, finalItem: string, output: string) => {
    const item = { ...turn, part_index: 0, complete: true };
    append("item.completed", { ...item, item_id: userItem.repeat(32), item_type: "user_message", text: input });
    append("item.completed", { ...item, item_id: finalItem.repeat(32), item_type: "assistant_message", channel: "final_answer", text: output });
    append("turn.state", { ...turn, state: "completed", final_item_id: finalItem.repeat(32) });
  };
  complete(oldTurn, "5", "Original project question", "6", "Original project reply");
  append("context.state", { ...oldTurn });
  const stepId = "9".repeat(32);
  const timing = { ...nextTurn, segment_id: "0".repeat(32), clock_epoch: "a".repeat(32), kind: "model", state: "open",
    model_step_id: stepId, start_unix_ms: null, start_offset_ms: null, end_offset_ms: null, duration_ms: null };
  const turns: Record<string, unknown>[] = [];
  const path = "I:\\fixture";
  let revision = 0;
  let hasDirectory = false;
  let deleted = false;
  let skillUseDisabled = false;
  let binding: { plugin_id: string; state: "active"; name: string; purpose: string; grants_complete: true; skill_current: true;
    directory_access: Record<string, "read" | "read_write"> } | null = null;
  const writes: Record<string, unknown>[] = [];
  const receiptReads: Record<string, unknown>[] = [];
  let deleteReceipt: Record<string, unknown> | undefined;
  const native = createInteractiveConversationRuntime(async (nativeName, operation, body) => {
    const request = body as Record<string, unknown>;
    assert.equal(nativeName, operation.replaceAll(".", "_"));
    const date = { created_at_unix_ms: 1, updated_at_unix_ms: 1 };
    const capabilities = { create_session: true, create_project: true, rename: true, delete: binding === null, set_directories: true, manage_project_plugin: true };
    const project = { project_id: projectId, title: "样例根项目", parent_project_id: null, has_directory: hasDirectory,
      directory_display_path: hasDirectory ? path : null, directories: hasDirectory ? [{ grant_ref: grant, display_path: path }] : [],
      revision, capabilities, project_plugin: binding, ...date };
    if (operation === "conversation.framework.project.list") return { projects: deleted ? [] : [
      project,
      { project_id: childId, title: "样例子项目", parent_project_id: projectId, has_directory: false, revision: 0,
        capabilities: { ...capabilities, create_project: false, set_directories: false }, ...date },
    ], next_cursor: null };
    if (operation === "conversation.framework.session.list") return { sessions: deleted ? [] : [{
      project_id: scope.project_id, title: "原会话", logical_project: false, owner_epoch: 0, permission_mode: "user_approval", state: "open", revision: 0,
      session: { authority: "workbench", source_workspace_id: "workspace", conversation_id: scope.conversation_id },
      target: { kind: "workbench" }, capabilities: { send: true, rename: true, close: true }, ...date,
    }], next_cursor: null };
    if (operation === "llm.interactive.model_options" || operation === "llm.interactive.events.read" || operation === "llm.interactive.turn.start") {
      assert.equal(request.project_id, scope.project_id);
      assert.equal(request.conversation_id, scope.conversation_id);
      if (operation === "llm.interactive.model_options") return { settings_revision: 1, catalog_revision: 1, default_model_option_ref: modelRef,
        options: [{ model_option_ref: modelRef, display_name: "Fixture", operations: ["chat"], capabilities: [], enabled: true, selectable: true, health: "healthy" }] };
      if (operation === "llm.interactive.events.read") return { events: events.slice(Number(request.after_sequence)), next_sequence: events.length,
        has_more: false, tail_incomplete: false };
      turns.push(request);
      const receipt = { ...nextTurn, action: "start", disposition: "accepted", model_option_ref: request.model_option_ref ?? modelRef,
        request_id: request.request_id, request_sha256: "b".repeat(64), text: request.text, attachment_ids: [] };
      append("turn.command", receipt);
      append("context.state", { ...nextTurn, window_tokens: 8192, input_limit_tokens: 7168, output_reserve_tokens: 1024,
        soft_limit_tokens: 6400, input_tokens: 7, media_tokens: 0, source: "compatibility_estimate", window_source: "configured_context_window" });
      append("effect.state", { ...nextTurn, timing: [timing] });
      append("timing.segment", { ...timing, state: "completed", outcome: "succeeded", start_unix_ms: 1_800_000_000_000,
        start_offset_ms: 4106944, end_offset_ms: 4111244, duration_ms: 4300 });
      append("model.usage", { ...nextTurn, step_id: stepId, kind: "model", status: "reported", input_tokens: 7, output_tokens: 3,
        total_tokens: 10, cached_input_tokens: null, reasoning_output_tokens: null, elapsed_ms: 4300, decode_ms: null });
      complete(nextTurn, "7", String(request.text), "8", "New project reply");
      return receipt;
    }
    assert.equal(request.project_id ?? (request.request as Record<string, unknown> | undefined)?.project_id, projectId);
    if (operation.endsWith(".directory.select")) {
      return { request_id: request.request_id, status: "selected", directory_selection_ref: selection, display_path: path };
    }
    if (operation.endsWith(".directory.update")) {
      assert.deepEqual(request.retain_grant_refs, []);
      assert.deepEqual(request.directory_selection_refs, [selection]);
      assert.equal(request.expected_revision, revision);
      assert.equal(hasDirectory, false);
      hasDirectory = true;
      revision += 1;
      return { mutation_id: request.mutation_id, project: { ...project, revision, has_directory: true,
        directory_display_path: path, directories: [{ grant_ref: grant, display_path: path }],
        capabilities: { ...capabilities, manage_project_plugin: false } } };
    }
    if (operation.endsWith(".view")) return { project_id: projectId, revision,
      binding: binding && skillUseDisabled ? { ...binding, state: "prepared", skill_current: false, skill_current_reason: "workbench_use_disabled" } : binding };
    if (operation === "conversation.framework.project.plugin.pages.list") return { project_id: projectId, plugin_id: pluginId,
      project_revision: revision, pages_revision: "0".repeat(64), pages: [] };
    if (operation.endsWith(".receipt")) {
      receiptReads.push(request);
      return request.operation === "delete" ? deleteReceipt : { status: "pending" };
    }
    writes.push(request);
    if (operation.endsWith(".convert")) {
      if (writes.length === 1) throw new DesktopRuntimeError("conversation.framework.project_plugin_management_denied", "");
      if (writes.length === 2) throw new DesktopRuntimeError("conversation.framework.project_plugin_channel_unavailable", "");
      if (writes.length === 3) throw new DesktopRuntimeError("conversation.framework.project_plugin_result_unknown", "");
      if (writes.length === 4) {
        assert.deepEqual(request, writes[2]);
        throw new DesktopRuntimeError("conversation.framework.project_plugin_task_pending", "");
      }
      if (writes.length === 5) assert.deepEqual(request, writes[2]);
      const access = (request.directory_access as Record<string, unknown>)[grant];
      assert.ok(access === "read" || access === "read_write");
      assert.equal(request.expected_revision, revision);
      binding = { plugin_id: pluginId, state: "active", name: String(request.name), purpose: String(request.purpose),
        directory_access: { [grant]: access }, grants_complete: true, skill_current: true };
    } else if (operation.endsWith(".update")) {
      assert.equal(request.plugin_id, pluginId);
      assert.ok(binding);
      binding = { ...binding, name: String(request.name) };
    } else if (operation.endsWith(".release")) binding = null;
    else if (operation.endsWith(".delete")) {
      assert.equal(request.plugin_id, pluginId);
      assert.equal(request.confirm_internal_only, true);
      deleted = true;
    }
    else assert.fail(operation);
    revision += 1;
    const receipt = { status: "committed", mutation_id: request.mutation_id, project_id: projectId, plugin_id: pluginId, committed_revision: revision };
    if (operation.endsWith(".delete")) {
      deleteReceipt = { ...receipt, private_material_cleanup: { removed: 1, absent: 0, retained: 1 } };
      throw new DesktopRuntimeError("conversation.framework.project_plugin_result_unknown", "");
    }
    return operation.endsWith(".release") ? { ...receipt, private_material_cleanup: { removed: 0, absent: 1, retained: 1 } } : receipt;
  }, { nativeProjectPlugins: true });

  const menu = async (label: string) => {
    const target = button(label); assert.ok(target, label);
    await act(async () => target.dispatchEvent(new dom.window.MouseEvent("contextmenu", { bubbles: true, cancelable: true })));
    const result = doc.querySelector('[role="menu"]'); assert.ok(result);
    return result;
  };
  const render = async (runtime: typeof native) => act(async () => react.render(<InteractiveConversationProvider active workspaceId="workspace" runtime={runtime}>
    <InteractiveWorkbenchSidebar /><InteractiveWorkbenchPage localAvailable />
  </InteractiveConversationProvider>));
  const observed = new Set<Element>();
  const previousObserver = Object.getOwnPropertyDescriptor(globalThis, "ResizeObserver");
  Object.defineProperty(globalThis, "ResizeObserver", { configurable: true, value: class {
    target?: Element;
    observe(target: Element) { this.target = target; observed.add(target); }
    disconnect() { if (this.target) observed.delete(this.target); }
  } });
  const inspector = () => {
    const side = doc.querySelector('aside[aria-label="会话侧栏"]'); assert.ok(side);
    return side;
  };
  try {
    const { projectPlugins: _disabled, ...unwired } = native;
    await render(unwired);
    assert.doesNotMatch((await menu("样例根项目")).textContent ?? "", /转换为项目插件/u);
    await render(native);
    assert.doesNotMatch((await menu("样例子项目")).textContent ?? "", /转换为项目插件/u);
    await click("原会话");
    const ordinary = doc.querySelector<HTMLElement>('.interactive-session[aria-label="原会话"]'); assert.ok(ordinary);
    const originalLayout = ordinary.closest(".interactive-workbench-layout"); assert.ok(originalLayout);
    assert.ok(observed.has(originalLayout));
    assert.match(inspector().textContent ?? "", /尚无装配记录.*部分历史信息缺失.*模型用量未记录/su);
    await input(ordinary.querySelector("textarea")!, "Ordinary chat remains writable");
    assert.equal(button("发送消息", ordinary)?.disabled, false);
    await input(ordinary.querySelector("textarea")!, "");
    await click("转换为项目插件", await menu("样例根项目"));
    const unbound = doc.querySelector("dialog"); assert.ok(unbound?.open);
    assert.ok(button("创建", unbound)?.disabled);
    await click("设置项目文件夹", unbound);
    const folders = doc.querySelector<HTMLDialogElement>('dialog[aria-label="设置项目文件夹"]'); assert.ok(folders?.open);
    await click("添加文件夹", folders);
    await click("确认", folders);
    assert.equal(writes.length, 0, "committing a Workbench folder grant does not convert the project");
    const dialog = doc.querySelector("dialog"); assert.ok(dialog?.open);
    assert.ok(button("创建", dialog)?.disabled);
    await input(dialog.querySelector("input")!, "样例插件");
    await input(dialog.querySelector("textarea")!, "按模板整理资料");
    const select = dialog.querySelector("select"); assert.ok(select);
    assert.equal(select.value, "");
    assert.ok(button("创建", dialog)?.disabled);
    await act(async () => { select.value = "read_write"; select.dispatchEvent(new dom.window.Event("change", { bubbles: true })); });
    await click("创建", dialog);
    assert.match(dialog.querySelector('[role="alert"]')?.textContent ?? "", /不能管理/u);
    assert.equal(dialog.querySelector("textarea")?.value, "按模板整理资料");
    await click("创建", dialog);
    assert.match(dialog.querySelector('[role="alert"]')?.textContent ?? "", /模型渠道不可用/u);
    assert.equal(dialog.querySelector("textarea")?.value, "按模板整理资料");
    await click("创建", dialog);
    assert.equal(doc.querySelector("dialog"), null);
    assert.equal(doc.querySelector('[aria-label="项目插件首页"]'), null);
    assert.deepEqual(writes[2]?.directory_access, { [grant]: "read_write" });
    await click("核对原操作");
    assert.equal(writes.length, 3);
    assert.deepEqual(receiptReads, [{ operation: "convert", request: writes[2] }]);
    await click("继续原操作");
    assert.match(doc.body.textContent ?? "", /工作台仍在生成 Skill/u);
    assert.equal(doc.querySelector('[aria-label="项目插件首页"]'), null);
    await click("继续原操作");
    const page = doc.querySelector('[aria-label="项目插件首页"]'); assert.ok(page);
    assert.match(page.textContent ?? "", /样例插件.*按模板整理资料.*旧导航 Skill：读写.*导航 Skill 已就绪/su);
    assert.equal(observed.has(originalLayout), false);
    const pluginTree = doc.querySelector('ul[aria-label="易辰项目插件"]'); assert.ok(pluginTree);
    assert.ok(button("样例插件", pluginTree));
    assert.equal(button("样例插件")?.closest("[hidden]"), null);
    assert.equal(doc.querySelector('ul[aria-label="项目与会话"]')?.textContent?.includes("样例插件") ?? false, false);
    assert.equal(button("样例子项目"), undefined);
    assert.equal(button("原会话"), undefined);
    await click("展开样例根项目的原项目目录");
    assert.ok(button("样例子项目", pluginTree));
    assert.ok(button("原会话", pluginTree));
    await click("折叠样例根项目的原项目目录");
    assert.equal(button("样例子项目"), undefined);
    assert.equal(button("样例插件")?.getAttribute("aria-current"), "page");
    await click("展开样例根项目的原项目目录");
    assert.ok(button("样例子项目"));
    assert.equal(button("原会话", pluginTree)?.closest('ul[aria-label="样例子项目"]')?.getAttribute("aria-label"), "样例子项目");
    await click("原会话", pluginTree);
    assert.equal(doc.querySelector('[aria-label="项目插件首页"]'), null);
    const chat = doc.querySelector<HTMLElement>('.interactive-session[aria-label="原会话"]'); assert.ok(chat);
    const restoredLayout = chat.closest(".interactive-workbench-layout"); assert.ok(restoredLayout);
    assert.notEqual(restoredLayout, originalLayout);
    assert.ok(observed.has(restoredLayout));
    assert.match(chat.textContent ?? "", /Original project question.*Original project reply/su);
    await click("时间线", inspector());
    assert.match(inspector().textContent ?? "", /此轮未记录时间段/u);
    assert.equal(turns.length, 0);
    await input(chat.querySelector("textarea")!, "Continue this project chat");
    assert.equal(button("发送消息", chat)?.disabled, false);
    await click("发送消息", chat);
    assert.equal(turns.length, 1);
    assert.equal(turns[0]?.text, "Continue this project chat");
    assert.equal(turns[0]?.model_option_ref, null, "default model is resolved by the native owner");
    assert.match(chat.textContent ?? "", /Original project reply.*Continue this project chat.*New project reply/su);
    assert.equal(chat.querySelector("textarea")?.value, "");
    assert.equal(inspector().querySelector("[data-time-offset]")?.textContent, "+0 秒");
    assert.equal(inspector().querySelector(".interactive-timeline__state")?.textContent, "4.3 秒");
    await click("信息", inspector());
    assert.match(inspector().querySelector('[aria-label="上下文"]')?.textContent ?? "", /最近装配输入.*8,192/u);
    assert.match(inspector().querySelector('[aria-label="会话用量"]')?.textContent ?? "", /累计 tokens10.*已记录请求1 次.*4\.3 秒/su);
    await click("样例插件");
    assert.ok(doc.querySelector('[aria-label="项目插件首页"]'));
    await click("返回对话");
    assert.equal(doc.querySelector('[aria-label="项目插件首页"]'), null);
    assert.match(doc.querySelector('.interactive-session[aria-label="原会话"]')?.textContent ?? "", /New project reply/u);
    assert.match(inspector().textContent ?? "", /已记录请求1 次/u);
    assert.equal(turns.length, 1, "returning to the same child conversation only reads its receipt");
    skillUseDisabled = true;
    await click("样例插件");
    assert.match(doc.querySelector('[aria-label="项目插件首页"]')?.textContent ?? "", /导航 Skill 已登记，尚未允许工作台使用/u);
    await click("编辑插件资料", await menu("样例插件"));
    const edit = doc.querySelector("dialog"); assert.ok(edit);
    await input(edit.querySelector("input")!, "更名后的插件");
    await click("保存", edit);
    assert.equal(writes.at(-1)?.mode, undefined, "a registered but not current Skill uses the normal update");
    assert.deepEqual(writes.at(-1)?.directory_access, { [grant]: "read_write" });
    assert.ok(button("更名后的插件"));
    await click("还原为普通项目", await menu("更名后的插件"));
    const release = doc.querySelector("dialog"); assert.ok(release);
    assert.match(release.textContent ?? "", /保留原项目、子项目和会话，以及所有外部目录和源文件/u);
    await click("还原为普通项目", release);
    const statuses = () => [...doc.querySelectorAll('[role="status"]')].map((row) => row.textContent).join("\n");
    assert.match(statuses(), /已还原为普通项目，项目、会话和外部原件均保留。项目私有副本：1 项在原位置无副本，保留或未确认清理 1 项。请勿重复提交原操作。/u);
    assert.equal(doc.querySelector('[aria-label="项目插件首页"]'), null);
    assert.ok(button("样例根项目"));
    assert.ok(button("样例子项目"));
    assert.ok(button("原会话"));
    await click("转换为项目插件", await menu("样例根项目"));
    const again = doc.querySelector("dialog"); assert.ok(again);
    await input(again.querySelector("textarea")!, "本机项目用途");
    const read = again.querySelector("select"); assert.ok(read);
    await act(async () => { read.value = "read"; read.dispatchEvent(new dom.window.Event("change", { bubbles: true })); });
    await click("创建", again);
    await click("删除项目及对话", await menu("样例根项目"));
    const removal = doc.querySelector("dialog"); assert.ok(removal);
    assert.match(removal.textContent ?? "", /保留已绑定的外部目录、原画、模型、外部 Skill 和作者页源文件/u);
    assert.equal(button("删除项目及对话", removal)?.disabled, true);
    await act(async () => removal.querySelector<HTMLInputElement>('input[type="checkbox"]')!.click());
    await click("删除项目及对话", removal);
    const writeCount = writes.length;
    assert.doesNotMatch(statuses(), /易辰内部的项目、子项目和会话已删除/u);
    await click("核对原操作");
    assert.deepEqual(receiptReads.at(-1), { operation: "delete", request: writes.at(-1) });
    assert.equal(writes.length, writeCount, "delete reconciliation never resubmits the deletion");
    assert.equal(button("核对原操作"), undefined);
    assert.equal(button("继续原操作"), undefined);
    assert.match(statuses(), /易辰内部的项目、子项目和会话已删除，外部原件保留。项目私有副本：已移除 1 项，保留或未确认清理 1 项。请勿重复提交原操作。/u);
    assert.equal(button("样例根项目"), undefined);
    assert.equal(button("样例子项目"), undefined);
    assert.equal(button("原会话"), undefined);
  } finally {
    await cleanup();
    if (previousObserver) Object.defineProperty(globalThis, "ResizeObserver", previousObserver);
    else Reflect.deleteProperty(globalThis, "ResizeObserver");
  }
});

test("an imported prepared plugin saves metadata and reconciles the receipt without a folder or Skill change", async () => {
  const { dom, doc, react, button, click, input, cleanup } = await openPluginDom();
  const projectId = "a".repeat(32);
  const pluginId = "b".repeat(32);
  const first = "c".repeat(32);
  const second = "d".repeat(32);
  const directories = [{ grant_ref: first, display_path: "I:\\import\\one" }, { grant_ref: second, display_path: "I:\\import\\two" }];
  const date = { created_at_unix_ms: 1, updated_at_unix_ms: 1 };
  const capabilities = { create_session: true, create_project: true, rename: true, delete: false, set_directories: true,
    inspect_project_plugin: true, manage_project_plugin: true };
  let revision = 1;
  let binding: { plugin_id: string; state: "prepared" | "active"; name: string; purpose: string; grants_complete: boolean;
    directory_access: Record<string, unknown>; skill_current?: boolean } = { plugin_id: pluginId, state: "prepared", name: "导入插件",
    purpose: "原用途", grants_complete: false, directory_access: {} };
  const writes: Record<string, unknown>[] = [];
  const reads: unknown[] = [];
  let committed: Record<string, unknown> | undefined;
  const runtime = createInteractiveConversationRuntime(async (nativeName, operation, body) => {
    const request = body as Record<string, unknown>;
    assert.equal(nativeName, operation.replaceAll(".", "_"));
    if (operation === "conversation.framework.project.list") return { projects: [{ project_id: projectId, title: "原始项目",
      parent_project_id: null, has_directory: true, directory_display_path: directories[0]!.display_path, directories,
      revision, capabilities, project_plugin: binding, ...date }], next_cursor: null };
    if (operation === "conversation.framework.session.list") return { sessions: [], next_cursor: null };
    if (operation.endsWith(".view")) return { project_id: projectId, revision, binding };
    if (operation === "conversation.framework.project.plugin.pages.list") return { project_id: projectId, plugin_id: pluginId,
      project_revision: revision, pages_revision: "0".repeat(64), pages: [] };
    if (operation.endsWith(".receipt")) { reads.push(request); return committed; }
    assert.equal(operation, "conversation.framework.project.plugin.update");
    assert.equal(request.expected_revision, revision);
    writes.push(request);
    revision += 1;
    committed = { status: "committed", project_id: projectId, plugin_id: pluginId, mutation_id: request.mutation_id, committed_revision: revision };
    binding = { ...binding, name: String(request.name), purpose: String(request.purpose) };
    if (request.mode === "metadata_only") throw new DesktopRuntimeError("conversation.framework.project_plugin_result_unknown", "");
    binding = { ...binding, state: "active", grants_complete: true, skill_current: true,
      directory_access: request.directory_access as Record<string, unknown> };
    return committed;
  }, { nativeProjectPlugins: true });
  const page = () => {
    const element = doc.querySelector('[aria-label="项目插件首页"]'); assert.ok(element);
    return element;
  };
  const edit = async () => {
    await click("编辑插件资料", page());
    const dialog = doc.querySelector("dialog"); assert.ok(dialog?.open);
    return dialog;
  };
  const change = async (select: HTMLSelectElement, value: string) => act(async () => {
    select.value = value;
    select.dispatchEvent(new dom.window.Event("change", { bubbles: true }));
  });
  try {
    await act(async () => react.render(<InteractiveConversationProvider active workspaceId="workspace" runtime={runtime}>
      <InteractiveWorkbenchSidebar /><InteractiveWorkbenchPage localAvailable />
    </InteractiveConversationProvider>));
    await click("导入插件");
    const dialog = await edit();
    assert.equal(dialog.querySelector("select"), null, "grant editing is opt-in for an unregistered plugin");
    await input(dialog.querySelector("textarea")!, "  修改后的用途  ");
    const generate = dialog.querySelector<HTMLInputElement>('input[type="checkbox"]'); assert.ok(generate);
    assert.equal(generate.checked, false);
    await act(async () => generate.click());
    assert.equal(button("生成", dialog)?.disabled, true);
    await change(dialog.querySelector("select")!, "read_write");
    await act(async () => generate.click());
    assert.equal(button("保存", dialog)?.disabled, false);
    await click("保存", dialog);
    assert.equal(writes.length, 1);
    assert.match(String(writes[0]!.mutation_id), /^[a-f0-9]{32}$/u);
    assert.deepEqual(writes[0], { mutation_id: writes[0]!.mutation_id, project_id: projectId, plugin_id: pluginId,
      expected_revision: 1, name: "导入插件", purpose: "修改后的用途", mode: "metadata_only" });
    assert.equal(doc.querySelector("dialog"), null);
    await click("核对原操作");
    assert.deepEqual(reads, [{ operation: "update", request: writes[0] }]);
    assert.equal(writes.length, 1, "an uncertain acknowledgement reads the original receipt instead of retrying");
    assert.match(page().textContent ?? "", /修改后的用途.*主目录.*附加目录.*尚未绑定完整 Skill/su);

    const publish = await edit();
    await act(async () => publish.querySelector<HTMLInputElement>('input[type="checkbox"]')!.click());
    const [one, two] = publish.querySelectorAll("select");
    assert.ok(one && two);
    await change(one, "read");
    assert.equal(button("生成", publish)?.disabled, true);
    await change(two, "read_write");
    await click("生成", publish);
    assert.equal(writes.length, 2);
    assert.equal(writes[1]?.mode, undefined);
    assert.deepEqual(writes[1]?.directory_access, { [first]: "read", [second]: "read_write" });
    assert.match(page().textContent ?? "", /导航 Skill 已就绪/u);
  } finally {
    await cleanup();
  }
});
