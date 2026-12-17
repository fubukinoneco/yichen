import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { test } from "node:test";
import { act, type ReactNode } from "react";
import { InteractiveConversationProvider, InteractiveWorkbenchPage, InteractiveWorkbenchSidebar } from "../src/modules/conversation/interactive-workbench.js";
import { interactiveConversationRuntime, type InteractiveConversationRuntime, type InteractiveSession } from "../src/platform/interactive-conversation-runtime.js";
import { interactiveScheduleRuntime, SCHEDULE_CAPACITY_WARNING, type InteractiveScheduleRuntime, type MutationResult, type ScheduleCreateRequest, type ScheduleDefinition, type ScheduleRecord, type ScheduleRemoveRequest, type ScheduleSetEnabledRequest, type ScheduleUpdateRequest } from "../src/platform/interactive-schedule-runtime.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";

function required<T>(value: T | null | undefined): T { assert.ok(value !== null && value !== undefined); return value; }
const id = (value: number) => value.toString(16).padStart(32, "0");
function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (cause: unknown) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}
function record(value: number, title: string, workspace = "workspace", revision = 1): ScheduleRecord {
  return { schedule_id: id(value), owner: { subject_id: "fixture", workspace_id: workspace }, revision,
    definition: { title, prompt: "检查项目", target: { kind: "new_conversation", project_id: null }, model_option_ref: null,
      timing: { kind: "once", at_unix_ms: Date.UTC(2032, 5, 12, 9) }, missed_policy: "skip", enabled: true },
    next_due_unix_ms: Date.UTC(2032, 5, 12, 9), created_at_unix_ms: 1, updated_at_unix_ms: revision };
}
function completed(value: number, revision = 1): ScheduleRecord {
  const row = record(value, `已完成样本 ${value}`, "workspace", revision);
  const due = required(row.next_due_unix_ms);
  return { ...row, next_due_unix_ms: null, state: "no_next_run", latest_occurrence: {
    occurrence_id: id(value + 100), schedule_revision: revision, due_unix_ms: due, updated_at_unix_ms: due, outcome: "completed", receipt: {},
  } };
}
function result(row: ScheduleRecord, removed = false): MutationResult {
  return { schedule_id: row.schedule_id, revision: row.revision, changed: true, removed, next_due_unix_ms: removed ? null : row.next_due_unix_ms };
}
function schedules(overrides: Partial<InteractiveScheduleRuntime> = {}): InteractiveScheduleRuntime {
  const unexpected = async (): Promise<never> => { throw new Error("unexpected fixture command"); };
  return { list: async () => [], get: unexpected, create: unexpected, update: unexpected, setEnabled: unexpected, remove: unexpected, ...overrides };
}
function conversation(overrides: Partial<InteractiveConversationRuntime> = {}): InteractiveConversationRuntime {
  const runtime = {
    ...interactiveConversationRuntime,
    listProjects: async () => ({ projects: [], nextCursor: null }),
    listSessions: async () => ({ sessions: [], nextCursor: null }),
    readEvents: async () => ({ events: [], nextSequence: 0, hasMore: false, tailIncomplete: false, retryAfterMs: null }),
    modelOptions: async () => ({ default_model_option_ref: null, options: [], settings_revision: 1, catalog_revision: 1 }),
    readAgents: async () => ({ self: { agent_uid: id(90), display_name: "会话", role: "general" as const, state: "idle" as const, turn_id: null },
      managerUid: null, children: [], peers: [], remaining: 0, nextCursor: null }),
    ...overrides,
  };
  // Keep fixtures wholly injected; neither optional native panel is exercised here.
  Object.defineProperties(runtime, { plugins: { configurable: true, value: undefined }, inspector: { configurable: true, value: undefined } });
  return runtime;
}
function app(runtime: InteractiveConversationRuntime, scheduleRuntime: InteractiveScheduleRuntime, workspaceId = "workspace", active = true,
  plugins: readonly { id: string; title: string; open: () => void }[] = []) {
  return <InteractiveConversationProvider active={active} workspaceId={workspaceId} runtime={runtime} scheduleRuntime={scheduleRuntime}>
    <InteractiveWorkbenchSidebar plugins={plugins} /><InteractiveWorkbenchPage localAvailable />
  </InteractiveConversationProvider>;
}
async function fixture() {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://validation.invalid/" });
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
  const react = createRoot(required(doc.getElementById("root")));
  const visible = (element: Element) => element.closest("[hidden]") === null;
  const button = (label: string, region: ParentNode = doc) => required([...region.querySelectorAll<HTMLButtonElement>("button")]
    .find((element) => visible(element) && (element.getAttribute("aria-label") ?? element.textContent?.trim()) === label));
  const control = (label: string) => required([...doc.querySelectorAll<HTMLInputElement | HTMLSelectElement | HTMLTextAreaElement>("input,select,textarea")]
    .find((element) => visible(element) && element.getAttribute("aria-label") === label));
  return { doc, dom, button, control,
    page: () => required(doc.querySelector<HTMLElement>("section.interactive-schedules:not([hidden])")),
    render: (node: ReactNode) => act(async () => react.render(node)),
    click: (element: HTMLElement) => act(async () => element.click()),
    set: (label: string, value: string) => act(async () => {
      const element = control(label);
      const prototype = element.tagName === "SELECT" ? dom.window.HTMLSelectElement.prototype : element.tagName === "TEXTAREA" ? dom.window.HTMLTextAreaElement.prototype : dom.window.HTMLInputElement.prototype;
      required(Object.getOwnPropertyDescriptor(prototype, "value")?.set).call(element, value);
      element.dispatchEvent(new dom.window.Event(element.tagName === "SELECT" ? "change" : "input", { bubbles: true }));
    }),
    close: async () => {
      await act(async () => react.unmount());
      for (const [name, descriptor] of previous) {
        if (descriptor) Object.defineProperty(globalThis, name, descriptor); else Reflect.deleteProperty(globalThis, name);
      }
      dom.window.close();
    },
  };
}

test("schedule entry is between new conversation and plugins, and navigation retains the conversation surface", async () => {
  const f = await fixture();
  const session: InteractiveSession = { project_id: id(2), logical_project: true, owner_epoch: 1, permission_mode: "user_approval",
    session: { authority: "workbench", source_workspace_id: "workspace", conversation_id: id(3) }, target: { kind: "workbench" },
    title: "进行中的会话", state: "open", revision: 1, created_at_unix_ms: 1, updated_at_unix_ms: 1,
    capabilities: { send: true, rename: true, close: true } };
  const runtime = conversation({ listSessions: async () => ({ sessions: [session], nextCursor: null }) });
  let reads = 0, opened = 0;
  const scheduleRuntime = schedules({ list: async () => { reads += 1; return [record(1, "检查")]; } });
  try {
    await f.render(app(runtime, scheduleRuntime, "workspace", true, [{ id: "fixture", title: "验证插件", open: () => { opened += 1; } }]));
    const newConversation = required(f.doc.querySelector(".next-new-conversation"));
    assert.equal(newConversation.nextElementSibling, f.button("定时任务"));
    assert.equal(newConversation.nextElementSibling?.nextElementSibling, f.button("插件").closest(".interactive-plugin-heading"));
    assert.equal(reads, 0);
    await f.click(f.button(session.title));
    const layout = required(f.doc.querySelector<HTMLElement>(".interactive-workbench-layout"));
    const sessionSurface = layout.querySelector(".interactive-session");
    await f.click(f.button("定时任务"));
    assert.equal(reads, 1);
    assert.equal(layout.hidden, true);
    assert.equal(f.doc.querySelector(".interactive-workbench-layout"), layout);
    if (sessionSurface) assert.equal(layout.querySelector(".interactive-session"), sessionSurface);
    assert.equal(f.button("定时任务").getAttribute("aria-current"), "page");
    await f.click(f.button("插件"));
    assert.equal(f.doc.querySelector("section.interactive-schedules:not([hidden])"), null);
    await f.click(f.button("验证插件"));
    assert.equal(opened, 1);
    await f.click(f.button("定时任务"));
    assert.equal(f.button("插件").getAttribute("aria-expanded"), "false");
    await f.click(f.button(session.title));
    assert.equal(layout.hidden, false);
    assert.match(layout.textContent ?? "", /进行中的会话/u);
    assert.equal(f.doc.querySelector(".interactive-workbench-layout"), layout);
  } finally { await f.close(); }
});

test("schedule storage warning leaves existing rows and pause control usable", async () => {
  const f = await fixture();
  const row = record(1, "检查");
  const runtime = schedules({
    directory: async () => ({ schedules: [row], warning: SCHEDULE_CAPACITY_WARNING }),
  });
  try {
    await f.render(app(conversation(), runtime));
    await f.click(f.button("定时任务"));
    assert.match(f.page().textContent ?? "", /定时任务存储受限/u);
    assert.match(f.page().textContent ?? "", /检查/u);
    assert.equal(f.button("暂停任务：检查").disabled, false);
  } finally { await f.close(); }
});

test("native schedules default only for canonical runtime; inactive and explicit undefined never access them", async () => {
  const f = await fixture();
  const restores: (() => void)[] = [];
  function replace(object: object, name: string, value: unknown) {
    const descriptor = required(Object.getOwnPropertyDescriptor(object, name));
    restores.push(() => Object.defineProperty(object, name, descriptor));
    Object.defineProperty(object, name, { ...descriptor, value });
  }
  let nativeReads = 0, injectedReads = 0;
  const runtime = conversation();
  const injected = schedules({ list: async () => { injectedReads += 1; return []; } });
  const children = <><InteractiveWorkbenchSidebar plugins={[]} /><InteractiveWorkbenchPage localAvailable /></>;
  try {
    replace(interactiveScheduleRuntime, "directory", async () => { nativeReads += 1; return { schedules: [], warning: null }; });
    replace(interactiveConversationRuntime, "listProjects", async () => ({ projects: [], nextCursor: null }));
    replace(interactiveConversationRuntime, "listSessions", async () => ({ sessions: [], nextCursor: null }));
    await f.render(<InteractiveConversationProvider active={false} workspaceId="workspace">{children}</InteractiveConversationProvider>);
    assert.equal(f.button("定时任务").disabled, true);
    await f.click(f.button("定时任务"));
    assert.equal(nativeReads, 0);
    await f.render(<InteractiveConversationProvider active workspaceId="workspace" runtime={runtime}>{children}</InteractiveConversationProvider>);
    assert.equal(f.button("定时任务").disabled, true);
    await f.click(f.button("定时任务"));
    assert.equal(nativeReads, 0);
    await f.render(<InteractiveConversationProvider active workspaceId="workspace" scheduleRuntime={undefined}>{children}</InteractiveConversationProvider>);
    assert.equal(f.button("定时任务").disabled, true);
    await f.render(app(runtime, injected, "workspace", false));
    await f.click(f.button("定时任务"));
    assert.equal(injectedReads, 0);
    await f.render(app(runtime, injected));
    assert.equal(injectedReads, 0);
    await f.click(f.button("定时任务"));
    assert.equal(injectedReads, 1);
    await f.render(<InteractiveConversationProvider active workspaceId="workspace">{children}</InteractiveConversationProvider>);
    assert.equal(f.doc.querySelector("section.interactive-schedules:not([hidden])"), null);
    await f.click(f.button("定时任务"));
    assert.equal(nativeReads, 1);
  } finally { await f.close(); for (const restore of restores.reverse()) restore(); }
});

test("late list/get results cannot reopen or populate a different workspace or runtime", async () => {
  const f = await fixture();
  const a = deferred<readonly ScheduleRecord[]>();
  const detail = deferred<ScheduleRecord>();
  const runtimeA = conversation(), runtimeB = conversation(), runtimeC = conversation();
  const rowB = record(2, "工作区乙", "b");
  const scheduleA = schedules({ list: () => a.promise });
  const scheduleB = schedules({ list: async () => [rowB], get: () => detail.promise });
  try {
    await f.render(app(runtimeA, scheduleA, "a"));
    await f.click(f.button("定时任务"));
    assert.match(f.page().textContent ?? "", /正在读取定时任务/u);
    await f.render(app(runtimeB, scheduleB, "b"));
    assert.equal(f.doc.querySelector("section.interactive-schedules:not([hidden])"), null);
    await f.click(f.button("定时任务"));
    await act(async () => a.resolve([record(1, "不得泄漏", "a")]));
    assert.match(f.page().textContent ?? "", /工作区乙/u);
    assert.doesNotMatch(f.page().textContent ?? "", /不得泄漏/u);
    await f.click(f.button("编辑任务：工作区乙"));
    await f.render(app(runtimeC, scheduleB, "b"));
    assert.equal(f.doc.querySelector("section.interactive-schedules:not([hidden])"), null);
    await act(async () => detail.resolve(rowB));
    await f.click(f.button("定时任务"));
    assert.equal(f.page().querySelector("form"), null);
    await f.render(app(runtimeC, scheduleB, "b", false));
    assert.equal(f.doc.querySelector("section.interactive-schedules:not([hidden])"), null);
    await f.render(app(runtimeC, scheduleB, "b"));
    assert.equal(f.doc.querySelector("section.interactive-schedules:not([hidden])"), null);
  } finally { await f.close(); }
});

test("back from a loading schedule ignores the late detail response", async () => {
  const f = await fixture(), detail = deferred<ScheduleRecord>();
  const row = record(1, "待编辑", "workspace");
  try {
    await f.render(app(conversation(), schedules({ list: async () => [row], get: () => detail.promise })));
    await f.click(f.button("定时任务")); await f.click(f.button("编辑任务：待编辑"));
    assert.equal(f.page().querySelector("table"), null);
    await f.click(f.button("返回定时任务列表"));
    await act(async () => detail.resolve(row));
    assert.ok(f.page().querySelector("table"));
    assert.equal(f.page().querySelector("form"), null);
  } finally { await f.close(); }
});

test("an uncertain create survives owner navigation and only manually replays the identical request", async () => {
  const f = await fixture();
  const pending = deferred<MutationResult>();
  const requests: ScheduleCreateRequest[] = [];
  let rows: readonly ScheduleRecord[] = [];
  const runtimeA = conversation(), runtimeB = conversation();
  const scheduleA = schedules({ list: async () => rows, create: async (request) => {
    requests.push(request);
    if (requests.length === 1) return pending.promise;
    const authoritative = record(10, "主机确认标题", "a");
    rows = [authoritative];
    return result(authoritative);
  } });
  const scheduleB = schedules({ list: async () => [record(20, "乙任务", "b")] });
  try {
    await f.render(app(runtimeA, scheduleA, "a"));
    await f.click(f.button("定时任务")); await f.click(f.button("新建任务"));
    await f.set("任务名称", "原始请求"); await f.set("提示词", "原始提示词"); await f.set("执行时间", "2032-06-12T09:10:11.123");
    await f.click(f.button("保存任务"));
    assert.equal(requests.length, 1);
    const original = required(requests[0]);
    assert.ok(original.operation_id.length > 0);
    await f.render(app(runtimeB, scheduleB, "b"));
    await f.click(f.button("定时任务"));
    await act(async () => pending.reject(new DesktopRuntimeError("conversation.framework.schedule_response_unconfirmed", "")));
    assert.doesNotMatch(f.page().textContent ?? "", /原始请求|操作结果未确认/u);
    assert.equal(requests.length, 1);
    await f.render(app(runtimeA, scheduleA, "a"));
    assert.equal(f.doc.querySelector("section.interactive-schedules:not([hidden])"), null);
    await f.click(f.button("定时任务"));
    assert.match(f.page().textContent ?? "", /操作结果未确认/u);
    assert.equal(f.button("新建任务").disabled, true);
    await f.click(f.button("刷新定时任务"));
    assert.equal(requests.length, 1);
    await f.click(f.button("核对原操作"));
    assert.equal(requests.length, 2);
    assert.equal(requests[1], original);
    assert.equal(requests[1]?.operation_id, original.operation_id);
    assert.deepEqual(original.definition.target, { kind: "new_conversation" });
    assert.equal("model_option_ref" in original.definition, false);
    assert.equal("enabled" in original.definition, false);
    assert.equal("missed_policy" in original.definition, false);
    assert.match(f.page().textContent ?? "", /主机确认标题/u);
    assert.doesNotMatch(f.page().textContent ?? "", /操作结果未确认/u);
  } finally { await f.close(); }
});

test("edit preserves unloaded target references; save, pause and confirmed removal use CAS and same-id reconciliation", async () => {
  const f = await fixture();
  const projects = deferred<Awaited<ReturnType<InteractiveConversationRuntime["listProjects"]>>>();
  const sessions = deferred<Awaited<ReturnType<InteractiveConversationRuntime["listSessions"]>>>();
  const lateTarget = deferred<InteractiveSession>();
  const legacy = `yichen://workbench/workspace/${id(31)}/${id(32)}?agent_uid=${id(99)}`;
  const shortId = Buffer.from(id(32), "hex").toString("base64url");
  const short = `yichen://wb/${shortId}.${"A".repeat(16)}`;
  const target = { project_id: id(31), session: { conversation_id: id(32) } } as InteractiveSession;
  const resolves: string[] = [];
  const runtime = conversation({ listProjects: () => projects.promise, listSessions: () => sessions.promise,
    async resolveSessionLink(link, workspaceId) {
      assert.equal(workspaceId, "workspace");
      resolves.push(link);
      if (link === legacy) return target;
      if (link === short) return lateTarget.promise;
      throw new Error("session_link_unavailable");
    },
  });
  let row = record(30, "原任务", "workspace", 7);
  row = { ...row, definition: { ...row.definition, target: { kind: "existing_conversation", project_id: id(31), conversation_id: id(32) },
    model_option_ref: "fixture/model-ref", timing: { kind: "calendar", frequency: "weekly", timezone: "America/New_York", local_time: "01:30", weekdays: [6, 0] } } };
  let rows: readonly ScheduleRecord[] = [row];
  const updates: ScheduleUpdateRequest[] = [], toggles: ScheduleSetEnabledRequest[] = [], removals: ScheduleRemoveRequest[] = [];
  let listReads = 0;
  const scheduleRuntime = schedules({
    list: async () => { listReads += 1; return rows; }, get: async () => row,
    update: async (request) => { updates.push(request); row = { ...row, revision: 8, definition: { ...row.definition, title: "主机修订", model_option_ref: null } }; rows = [row]; return result(row); },
    setEnabled: async (request) => {
      toggles.push(request);
      if (toggles.length === 1) throw new DesktopRuntimeError("conversation.framework.schedule_response_unconfirmed", "");
      row = { ...row, revision: 9, definition: { ...row.definition, enabled: false }, next_due_unix_ms: null }; rows = [row]; return result(row);
    },
    remove: async (request) => {
      removals.push(request);
      if (removals.length === 1) throw new DesktopRuntimeError("conversation.framework.schedule_response_unconfirmed", "");
      rows = []; return result({ ...row, revision: 10 }, true);
    },
  });
  try {
    await f.render(app(runtime, scheduleRuntime)); await f.click(f.button("定时任务")); await f.click(f.button("编辑任务：原任务"));
    assert.equal(f.doc.querySelector(".interactive-schedules__table"), null);
    await f.click(f.button("返回定时任务列表"));
    assert.ok(f.doc.querySelector(".interactive-schedules__table"));
    assert.equal(f.doc.querySelector('form[aria-label="编辑定时任务"]'), null);
    assert.equal(updates.length, 0);
    await f.click(f.button("编辑任务：原任务"));
    assert.equal(f.control("项目引用").value, id(31));
    assert.equal(f.control("会话引用").value, id(32));
    assert.equal(f.control("模型引用").value, "fixture/model-ref");
    await f.set("会话引用", `yichen://workbench/other/${id(31)}/${id(32)}?agent_uid=${id(99)}`);
    assert.match(f.page().textContent ?? "", /不属于当前工作区/u);
    await f.set("会话引用", "yichen://wb/" + "A".repeat(5000));
    assert.match(f.page().textContent ?? "", /对话引用过长/u);
    assert.deepEqual(resolves, []);
    await f.set("会话引用", short.replace(/A$/u, "B"));
    assert.match(f.page().textContent ?? "", /未能核对这个对话链接/u);
    await f.set("会话引用", short);
    assert.equal(f.button("保存任务").disabled, true);
    await f.set("项目引用", id(33));
    await act(async () => { lateTarget.resolve(target); });
    assert.equal(f.control("项目引用").value, id(33));
    assert.equal(f.control("会话引用").value, short);
    await f.set("会话引用", shortId);
    assert.equal(f.control("会话引用").value, id(32));
    await f.set("项目引用", "");
    await f.set("会话引用", legacy);
    assert.equal(f.control("会话引用").value, id(32));
    assert.deepEqual(resolves, [short.replace(/A$/u, "B"), short, legacy]);
    await act(async () => { projects.resolve({ projects: [], nextCursor: null }); sessions.resolve({ sessions: [], nextCursor: null }); });
    assert.equal(f.control("项目引用").value, id(31));
    assert.equal(f.control("会话引用").value, id(32));
    await f.set("重复方式", "monthly"); await f.set("每月日期", "31"); await f.set("重复方式", "weekly");
    await f.set("任务名称", "客户端草稿"); await f.set("模型引用", ""); await f.click(f.button("保存任务"));
    const update = required(updates[0]);
    assert.equal(update.expected_revision, 7);
    assert.deepEqual(update.definition.target, { kind: "existing_conversation", project_id: id(31), conversation_id: id(32) });
    assert.equal(update.definition.model_option_ref, null);
    assert.deepEqual(update.definition.timing, { kind: "calendar", frequency: "weekly", timezone: "America/New_York", local_time: "01:30", weekdays: [6, 0] });
    assert.equal(listReads, 2);
    await f.click(f.button("暂停任务：主机修订"));
    assert.equal(required(toggles[0]).expected_revision, 8);
    assert.equal(toggles[0]?.enabled, false);
    assert.equal(f.button("新建任务").disabled, true);
    await f.click(f.button("核对原操作"));
    assert.equal(toggles[1], toggles[0]);
    assert.equal(listReads, 3);
    assert.ok(f.button("启用任务：主机修订"));
    await f.click(f.button("删除任务：主机修订"));
    const confirmation = required(f.doc.querySelector("dialog"));
    assert.match(confirmation.textContent ?? "", /删除定时任务/u);
    assert.equal(removals.length, 0);
    await f.click(f.button("删除", confirmation));
    assert.equal(required(removals[0]).expected_revision, 9);
    await f.click(f.button("核对原操作"));
    assert.equal(removals[1], removals[0]);
    assert.equal(listReads, 4);
    assert.match(f.page().textContent ?? "", /暂无定时任务/u);
  } finally { await f.close(); }
});

test("bulk cleanup confirms once and removes only completed one-shot schedules at their current revision", async () => {
  const f = await fixture();
  const first = completed(1, 7), second = completed(2, 9), old = completed(3);
  const history = required(old.latest_occurrence);
  const survivors: ScheduleRecord[] = [record(4, "未到期"), { ...old, revision: 2 },
    { ...completed(5), next_due_unix_ms: history.due_unix_ms + 60_000, state: "scheduled",
      definition: { ...old.definition, timing: { kind: "interval", start_unix_ms: history.due_unix_ms, interval_seconds: 60 } } },
    { ...completed(6), state: "paused", definition: { ...old.definition, enabled: false } },
    { ...completed(7), latest_occurrence: { ...history, outcome: "failed" } },
    { ...completed(8), latest_occurrence: { ...history, outcome: "accepted" } },
    { ...completed(9), latest_occurrence: null },
  ];
  let rows = [first, second, ...survivors], reads = 0;
  const calls: ScheduleRemoveRequest[] = [];
  const scheduleRuntime = schedules({ list: async () => { reads += 1; return rows; }, remove: async (request) => {
    const row = required(rows.find(({ schedule_id }) => schedule_id === request.schedule_id));
    calls.push(request);
    rows = rows.filter((item) => item !== row);
    return result({ ...row, revision: row.revision + 1 }, true);
  } });
  try {
    await f.render(app(conversation(), scheduleRuntime)); await f.click(f.button("定时任务"));
    await f.click(f.button("删除已完成任务"));
    const dialog = required(f.doc.querySelector("dialog"));
    assert.match(dialog.textContent ?? "", /当前工作区内 2 个已完成的一次性任务/u);
    assert.equal(calls.length, 0);
    await f.click(f.button("取消", dialog));
    assert.equal(calls.length, 0);
    await f.click(f.button("删除已完成任务"));
    await f.click(f.button("删除", required(f.doc.querySelector("dialog"))));
    assert.deepEqual(calls.map(({ schedule_id, expected_revision }) => [schedule_id, expected_revision]), [[id(1), 7], [id(2), 9]]);
    assert.notEqual(calls[0]?.operation_id, calls[1]?.operation_id);
    assert.equal(reads, 2);
    assert.deepEqual(rows, survivors);
    assert.equal(f.button("删除已完成任务").disabled, true);
  } finally { await f.close(); }
});

test("bulk cleanup stops on an unconfirmed removal; reconciliation only replays that exact request", async () => {
  const f = await fixture();
  let rows = [completed(1), completed(2), completed(3)];
  const calls: ScheduleRemoveRequest[] = [];
  const scheduleRuntime = schedules({ list: async () => rows, remove: async (request) => {
    calls.push(request);
    if (calls.length === 2) throw new DesktopRuntimeError("conversation.framework.schedule_response_unconfirmed", "");
    const row = required(rows.find(({ schedule_id }) => schedule_id === request.schedule_id));
    rows = rows.filter((item) => item !== row);
    return result({ ...row, revision: row.revision + 1 }, true);
  } });
  try {
    await f.render(app(conversation(), scheduleRuntime)); await f.click(f.button("定时任务"));
    await f.click(f.button("删除已完成任务")); await f.click(f.button("删除", required(f.doc.querySelector("dialog"))));
    assert.deepEqual(calls.map(({ schedule_id }) => schedule_id), [id(1), id(2)]);
    assert.match(f.page().textContent ?? "", /已删除 1 个任务，批量删除已停止。操作结果未确认。/u);
    assert.equal(f.button("删除已完成任务").disabled, true);
    await f.click(f.button("核对原操作"));
    assert.equal(calls[2], calls[1]);
    assert.deepEqual(rows.map(({ schedule_id }) => schedule_id), [id(3)]);
    assert.equal(f.button("删除已完成任务").disabled, false);
  } finally { await f.close(); }
});

test("bulk cleanup never dispatches remaining removals after changing workspace", async () => {
  const f = await fixture();
  const runtime = conversation();
  const first = completed(1), second = completed(2);
  const pending = deferred<MutationResult>();
  const calls: ScheduleRemoveRequest[] = [];
  const scheduleRuntime = schedules({ list: async () => [first, second], remove: (request) => {
    calls.push(request);
    return pending.promise;
  } });
  try {
    await f.render(app(runtime, scheduleRuntime)); await f.click(f.button("定时任务"));
    await f.click(f.button("删除已完成任务")); await f.click(f.button("删除", required(f.doc.querySelector("dialog"))));
    assert.deepEqual(calls.map(({ schedule_id }) => schedule_id), [id(1)]);
    await f.render(app(runtime, scheduleRuntime, "other-workspace"));
    await act(async () => pending.resolve(result({ ...first, revision: first.revision + 1 }, true)));
    assert.deepEqual(calls.map(({ schedule_id }) => schedule_id), [id(1)]);
  } finally { await f.close(); }
});

test("timing drafts retain independent selectors, convert absolute UTC/local explicitly, and pass calendar zones through", async () => {
  const f = await fixture();
  const requests: ScheduleCreateRequest[] = [];
  let rows: ScheduleRecord[] = [];
  const scheduleRuntime = schedules({ list: async () => rows, create: async (request) => {
    requests.push(request);
    const base = record(100 + requests.length, request.definition.title);
    // These are fixture defaults, not frontend assumptions about native defaults.
    const definition: ScheduleDefinition = { ...base.definition, ...request.definition,
      target: request.definition.target.kind === "existing_conversation" ? request.definition.target : { kind: "new_conversation", project_id: request.definition.target.project_id ?? null } };
    const row = { ...base, definition }; rows = [...rows, row]; return result(row);
  } });
  async function draft(name: string) {
    await f.click(f.button("新建任务")); await f.set("任务名称", name); await f.set("提示词", "执行检查");
  }
  try {
    await f.render(app(conversation(), scheduleRuntime)); await f.click(f.button("定时任务"));
    await draft("单次"); await f.set("执行时间", "2034-06-12T09:10:11.123");
    await f.set("时间基准", "local"); await f.set("时间基准", "utc"); await f.click(f.button("保存任务"));
    assert.deepEqual(requests[0]?.definition.timing, { kind: "once", at_unix_ms: Date.UTC(2034, 5, 12, 9, 10, 11, 123) });
    await draft("间隔"); await f.set("执行时间", "2034-06-12T08:00:00.125"); await f.set("重复方式", "interval");
    await f.set("时间基准", "local"); await f.set("开始时间", "2034-06-12T15:20:30.250"); await f.set("间隔秒数", "90");
    await f.set("重复方式", "once"); await f.set("重复方式", "interval");
    assert.equal(f.control("间隔秒数").value, "90");
    await f.click(f.button("保存任务"));
    assert.deepEqual(requests[1]?.definition.timing, { kind: "interval", start_unix_ms: new Date(2034, 5, 12, 15, 20, 30, 250).getTime(), interval_seconds: 90 });
    for (const kind of ["daily", "weekly", "monthly", "yearly"] as const) {
      await draft(kind); await f.set("重复方式", kind); await f.set("时区", "America/New_York"); await f.set("本地时间", "01:30");
      if (kind === "weekly") { await f.click(f.control("周一")); await f.click(f.control("周日")); }
      if (kind === "monthly") await f.set("每月日期", "31");
      if (kind === "yearly") {
        await f.set("月份", "2"); await f.set("每年日期", "30");
        const before = requests.length; await f.click(f.button("保存任务")); assert.equal(requests.length, before);
        assert.match(f.page().textContent ?? "", /月份与日期不匹配/u);
        await f.set("每年日期", "29"); await f.set("重复方式", "monthly"); await f.set("每月日期", "31");
        await f.set("重复方式", "yearly"); assert.equal(f.control("每年日期").value, "29");
        await f.set("重复方式", "monthly"); assert.equal(f.control("每月日期").value, "31"); await f.set("重复方式", "yearly");
      }
      await f.click(f.button("保存任务"));
    }
    assert.deepEqual(requests.slice(2).map((request) => request.definition.timing), [
      { kind: "calendar", frequency: "daily", timezone: "America/New_York", local_time: "01:30" },
      { kind: "calendar", frequency: "weekly", timezone: "America/New_York", local_time: "01:30", weekdays: [0, 6] },
      { kind: "calendar", frequency: "monthly", timezone: "America/New_York", local_time: "01:30", day: 31 },
      { kind: "calendar", frequency: "yearly", timezone: "America/New_York", local_time: "01:30", month: 2, day: 29 },
    ]);
    for (const request of requests) {
      assert.deepEqual(request.definition.target, { kind: "new_conversation" });
      assert.equal("model_option_ref" in request.definition, false);
      assert.equal("enabled" in request.definition, false);
      assert.equal("missed_policy" in request.definition, false);
    }
  } finally { await f.close(); }
});
