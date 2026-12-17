import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { test } from "node:test";
import { act } from "react";
import { InteractiveConversationProvider, InteractiveWorkbenchPage, InteractiveWorkbenchSidebar } from "../src/modules/conversation/interactive-workbench.js";
import {
  createInteractiveConversationRuntime, interactiveScopeOf, type InteractiveConversationRef, type InteractiveConversationRuntime,
  type InteractiveDirectoryOperation, type InteractiveEvent, type InteractiveModelOptions, type InteractiveProject,
  type InteractiveSession, type InteractiveSessionCommand, type InteractiveTurnCommand, type InteractiveTurnReceipt,
} from "../src/platform/interactive-conversation-runtime.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";

function required<T>(value: T | null | undefined): T {
  assert.ok(value !== null && value !== undefined);
  return value;
}
function deferred() {
  let done!: () => void;
  const promise = new Promise<void>((resolve) => { done = resolve; });
  return { promise, done };
}
const id = (value: number) => value.toString(16).padStart(32, "0");
const defaultRef = "fixture:default";
const alternateRef = "fixture:alternate";
const cliRef = "official-cli:codex";
const model = (ref: string, name: string) => ({ model_option_ref: ref, display_name: name, operations: ["chat"],
  capabilities: [], health: "healthy" as const, selectable: true, enabled: true });
const options: InteractiveModelOptions = { default_model_option_ref: defaultRef, settings_revision: 1, catalog_revision: 2,
  options: [model(defaultRef, "默认对话模型"), model(alternateRef, "备用对话模型"),
    { ...model("fixture:review", "审批专用"), capabilities: ["approval_review_only"] },
    { ...model("fixture:ocr", "视觉专用"), operations: ["image_understanding"] },
    { ...model("fixture:offline", "已停用"), enabled: false, selectable: false }] };
const cliOption = { ...model(cliRef, "GPT Codex CLI"), capabilities: ["official_cli_harness"] };
const project = (value: number, title: string, parent: number | null, canCreate = true): InteractiveProject => ({
  project_id: id(value), title, revision: 1, created_at_unix_ms: 1, updated_at_unix_ms: 1, has_directory: false,
  parent_project_id: parent === null ? null : id(parent),
  capabilities: { create_project: parent === null, create_session: canCreate, rename: true, delete: true },
});
const parent = project(1, "父项目", null);
const child = project(2, "子项目", 1);
const readonlyProject = project(3, "只读项目", null, false);
const session = (value: number, title: string, projectId: string | null): InteractiveSession => ({
  project_id: projectId ?? id(500 + value), logical_project: projectId === null, owner_epoch: 1, permission_mode: "auto_review",
  session: { authority: "workbench", source_workspace_id: "workspace", conversation_id: id(value) }, target: { kind: "workbench" },
  title, state: "open", revision: 1, created_at_unix_ms: 1, updated_at_unix_ms: 1, capabilities: { send: true, rename: true, close: true },
});

async function fixture() {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://validation.invalid/", pretendToBeVisual: true });
  const doc = dom.window.document as Document;
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({ window: dom.window, document: doc, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  }
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(required(doc.getElementById("root")));
  const rows: InteractiveSession[] = [];
  const creates: InteractiveSessionCommand[] = [];
  const receipts: InteractiveDirectoryOperation[] = [];
  const scopedLists: [string | null, string][] = [];
  const catalogReads: InteractiveConversationRef[] = [];
  const turnWrites: InteractiveTurnCommand[] = [];
  const history = new Map<string, InteractiveEvent[]>();
  const hooks: { create?: (row: InteractiveSession) => Promise<InteractiveSession>;
    draftCatalog?: () => Promise<InteractiveModelOptions | void>;
    catalog?: (scope: InteractiveConversationRef) => Promise<InteractiveModelOptions>;
    firstRead?: (scope: InteractiveConversationRef) => Promise<void>;
    receipt?: InteractiveSession; pageRecovery?: boolean; } = {};
  const noInvoke = () => assert.fail("draft metadata must use the authorized existing snapshot reader");
  const { draftModelOptions } = createInteractiveConversationRuntime(noInvoke, {
    readControlSnapshot: async () => {
      const next = await hooks.draftCatalog?.() ?? options;
      return { schema_version: "2.0", operation: "llm.control.snapshot.result",
        settings: { settings_revision: next.settings_revision }, model_settings: { default_main_model_ref: next.default_model_option_ref },
        model_options: next };
    },
  });
  const runtime: InteractiveConversationRuntime = {
    draftModelOptions: required(draftModelOptions),
    listProjects: async () => ({ projects: [parent, child, readonlyProject], nextCursor: null }),
    listSessions: async (cursor = null, projectId = null) => {
      if (projectId === null) return { sessions: rows.slice(), nextCursor: null };
      scopedLists.push([cursor, projectId]);
      if (hooks.pageRecovery && cursor === null) return { sessions: [], nextCursor: "receipt-page" };
      return { sessions: rows.filter((row) => row.project_id === projectId), nextCursor: null };
    },
    mutateSession: async (operation) => {
      assert.ok(operation.action === "create");
      creates.push(operation);
      const row = session(30 + creates.length, operation.request.title, operation.request.project_id);
      rows.push(row);
      return hooks.create?.(row) ?? row;
    },
    readDirectoryReceipt: async (operation) => {
      receipts.push(operation);
      return hooks.receipt === undefined ? { status: "unknown" }
        : { status: "committed", project_id: hooks.receipt.project_id, conversation_id: hooks.receipt.session.conversation_id };
    },
    modelOptions: async (scope) => { catalogReads.push(scope); return hooks.catalog?.(scope) ?? options; },
    readEvents: async (scope, after) => {
      await hooks.firstRead?.(scope);
      const events = history.get(scope.conversation_id)?.slice(after) ?? [];
      return { events, nextSequence: after + events.length, hasMore: false, tailIncomplete: false, retryAfterMs: null };
    },
    turn: async (command) => {
      assert.ok(command.action === "start");
      turnWrites.push(command);
      const receipt: InteractiveTurnReceipt = { action: "start", disposition: "accepted", text: command.request.text,
        request_id: command.request.request_id, request_sha256: "a".repeat(64), turn_id: id(100 + turnWrites.length), turn_epoch: id(1),
        model_option_ref: command.request.model_option_ref ?? defaultRef, attachment_ids: [] };
      history.set(command.request.conversation_id, [
        { kind: "turn.command", eventId: id(1000), sequence: 1, payload: receipt },
        { kind: "turn.state", eventId: id(1001), sequence: 2,
          payload: { turn_id: receipt.turn_id, turn_epoch: receipt.turn_epoch, state: "completed", code: null } },
      ]);
      return receipt;
    },
    readAgents: async () => ({ self: { agent_uid: id(700), role: "general", state: "idle", turn_id: null },
      managerUid: null, children: [], peers: [], remaining: 0, nextCursor: null }),
    resolveApproval: noInvoke, mutateProject: noInvoke, selectProjectDirectory: noInvoke,
  };
  const findButton = (label: string) => [...doc.querySelectorAll("button")]
    .find((entry) => (entry.getAttribute("aria-label") ?? entry.textContent?.trim()) === label && entry.closest("[hidden]") === null);
  const click = (label: string) => act(async () => required(findButton(label)).click());
  const draft = () => required(doc.querySelector("textarea"));
  const type = (value: string) => act(async () => {
    required(Object.getOwnPropertyDescriptor(dom.window.HTMLTextAreaElement.prototype, "value")?.set).call(draft(), value);
    draft().dispatchEvent(new dom.window.Event("input", { bubbles: true }));
  });
  const submit = () => required(draft().form).dispatchEvent(new dom.window.Event("submit", { bubbles: true, cancelable: true }));
  const start = (composeVisible = true) => act(async () => root.render(<InteractiveConversationProvider active composeVisible={composeVisible} workspaceId="workspace" runtime={runtime}>
    <InteractiveWorkbenchSidebar plugins={[]} /><InteractiveWorkbenchPage localAvailable />
  </InteractiveConversationProvider>));
  const close = async () => {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [name, descriptor] of previous) {
      if (descriptor === undefined) Reflect.deleteProperty(globalThis, name);
      else Object.defineProperty(globalThis, name, descriptor);
    }
  };
  return { doc, rows, creates, receipts, scopedLists, catalogReads, turnWrites, hooks, findButton, click, draft, type, submit, start, close };
}

test("empty workspace recovers the catalog during startup without creating or replaying a turn", async () => {
  const f = await fixture();
  const nextRead = deferred();
  let reads = 0;
  f.hooks.draftCatalog = async () => {
    if (++reads === 1) throw new DesktopRuntimeError("llm.workbench.runtime_unavailable", "");
    nextRead.done();
  };
  try {
    await f.start();
    assert.equal(f.findButton("选择模型：模型目录未就绪")?.disabled, true);
    assert.match(f.doc.body.textContent ?? "", /工作台正在启动，等待模型目录/u);
    await f.type("冷启动期间保留草稿");
    await act(async () => { f.submit(); });
    assert.equal(f.creates.length, 0);
    await act(async () => nextRead.promise);
    assert.equal(reads, 2);
    assert.ok(f.findButton("选择模型：默认对话模型"));
    assert.equal(f.draft().value, "冷启动期间保留草稿");
    assert.equal(f.creates.length, 0);
    assert.equal(f.turnWrites.length, 0);
  } finally {
    await f.close();
  }
});

test("returning from settings reloads the draft model catalog and preserves the unsent message", async () => {
  const f = await fixture();
  let reads = 0;
  let snapshot = options;
  f.hooks.draftCatalog = async () => { reads += 1; return snapshot; };
  try {
    await f.start();
    assert.ok(f.findButton("选择模型：默认对话模型"));
    await f.type("设置后继续编辑");
    await f.start(false);
    snapshot = { ...options, default_model_option_ref: alternateRef, settings_revision: 2 };
    assert.equal(reads, 1);
    await act(async () => { f.submit(); });
    assert.equal(f.creates.length, 0);

    await f.start();
    assert.equal(reads, 2);
    assert.ok(f.findButton("选择模型：备用对话模型"));
    assert.equal(f.draft().value, "设置后继续编辑");
    assert.equal(f.creates.length, 0);
    assert.equal(f.turnWrites.length, 0);
  } finally { await f.close(); }
});

test("a conversation preview cannot bypass the default model required to start the Workbench", async () => {
  const f = await fixture();
  f.hooks.draftCatalog = async () => ({ ...options, default_model_option_ref: null });
  try {
    await f.start();
    await f.click("选择模型：无可用默认模型");
    await f.click("备用对话模型");
    await f.type("保留尚未发送的消息");
    await act(async () => { f.submit(); });
    assert.match(f.doc.body.textContent ?? "", /工作台默认对话模型未配置或不可用/u);
    assert.equal(f.draft().value, "保留尚未发送的消息");
    assert.equal(f.creates.length, 0);
    assert.equal(f.turnWrites.length, 0);
  } finally {
    await f.close();
  }
});

test("native draft previews only CLI entries, without changing the provider default or fallback", async () => {
  let disconnected = false;
  const runtime = createInteractiveConversationRuntime(async (native, operation, request) => {
    assert.equal(native, "llm_interactive_model_options");
    assert.equal(operation, "llm.interactive.model_options");
    assert.deepEqual(request, { draft: true });
    if (disconnected) throw new Error("Furnace unavailable");
    return { ...options, default_model_option_ref: cliRef, options: [cliOption,
      { ...cliOption, model_option_ref: "official-cli:unknown" }] };
  }, { nativeCliModelOptions: true, readControlSnapshot: async () => ({ schema_version: "2.0", operation: "llm.control.snapshot.result",
    settings: { settings_revision: options.settings_revision }, model_settings: { default_main_model_ref: defaultRef }, model_options: options }) });
  const read = required(runtime.draftModelOptions);
  const preview = await read();
  assert.equal(preview.default_model_option_ref, defaultRef);
  assert.deepEqual(preview.options.map((row) => row.model_option_ref), [...options.options.map((row) => row.model_option_ref), cliRef]);
  disconnected = true;
  assert.equal((await read()).options.length, options.options.length);
});

test("first send preserves an explicit CLI choice after the session catalog rechecks it", async () => {
  const f = await fixture();
  const catalog = { ...options, default_model_option_ref: null, options: [...options.options, cliOption] };
  f.hooks.draftCatalog = async () => catalog;
  f.hooks.catalog = async () => catalog;
  try {
    await f.start();
    await f.click("选择模型：无可用默认模型");
    const cli = required([...f.doc.querySelectorAll<HTMLButtonElement>('[role="option"]')]
      .find((row) => row.textContent?.includes("GPT Codex CLI")));
    await act(async () => cli.click());
    await f.type("显式执行 CLI");
    await act(async () => { f.submit(); });
    assert.equal(f.creates.length, 1);
    assert.equal(f.turnWrites.length, 1);
    const command = required(f.turnWrites[0]);
    assert.ok(command.action === "start");
    assert.equal(command.request.model_option_ref, cliRef);
  } finally { await f.close(); }
});

test("an oversized first draft creates nothing; the exact edited message creates and sends once", async () => {
  const f = await fixture();
  const tail = "\n首条完整正文\u{1f4ac}";
  const exact = "a".repeat(24_576 - Buffer.byteLength(tail)) + tail;
  try {
    await f.start();
    await f.click("在子项目中开始新对话");
    await f.type(exact + "!");
    assert.equal(f.draft().value, exact + "!");
    assert.equal(f.findButton("发送消息")?.disabled, true);
    assert.match(f.doc.querySelector('[role="alert"]')?.textContent ?? "", /24,576 字节/u);
    await act(async () => { f.submit(); });
    assert.deepEqual([f.creates.length, f.turnWrites.length], [0, 0]);
    assert.equal(f.draft().value, exact + "!");

    await f.type(exact);
    await act(async () => { f.submit(); f.submit(); });
    assert.deepEqual([f.creates.length, f.turnWrites.length], [1, 1]);
    const created = required(f.rows[0]);
    assert.equal(created.project_id, child.project_id);
    assert.equal(created.title, "a".repeat(20));
    const turn = required(f.turnWrites[0]);
    assert.equal(turn.action, "start");
    assert.equal(turn.request.text, exact);
  } finally { await f.close(); }
});

test("empty and project drafts create only on valid send, then share the scoped first-turn admission", async () => {
  const f = await fixture();
  const catalog = deferred(), tail = deferred();
  f.hooks.catalog = async () => { await catalog.promise; return options; };
  f.hooks.firstRead = () => tail.promise;
  try {
    await f.start();
    assert.ok(f.findButton("选择模型：默认对话模型"));
    assert.equal(f.findButton("添加附件")?.disabled, true, "no attachment owner exists before creation");
    assert.match(f.findButton("添加附件")?.title ?? "", /选择.*会话.*再添加附件/);
    assert.equal(f.findButton("在只读项目中开始新对话"), undefined);
    await f.click("选择模型：默认对话模型");
    const list = required(f.doc.querySelector('[role="listbox"]'));
    assert.match(list.textContent ?? "", /默认对话模型.*备用对话模型/u);
    assert.doesNotMatch(list.textContent ?? "", /审批专用|视觉专用|已停用/u);
    await f.click("选择模型：默认对话模型");
    await f.type("  \n  ");
    await act(async () => { f.submit(); });
    assert.equal(f.creates.length, 0);
    assert.equal(f.catalogReads.length, 0);

    const title = "\u{1f4ac}新消息 继续处理这段内容说明它保留整段";
    const message = "\u{1f4ac}新消息\n继续处理这段内容说明它保留整段正文";
    await f.type(`  ${message}  `);
    await act(async () => { f.submit(); f.submit(); });
    assert.equal(f.creates.length, 1, "same form submission cannot create twice");
    const standalone = required(f.rows[0]);
    const create = required(f.creates[0]);
    assert.equal(create.action, "create");
    assert.equal(create.request.project_id, null);
    assert.equal("permission_mode" in create.request, false, "owner's authoritative approval default is used");
    assert.equal(standalone.title, title);
    assert.deepEqual(f.catalogReads, [interactiveScopeOf(standalone)]);
    assert.equal(f.turnWrites.length, 0);
    await act(async () => catalog.done());
    assert.equal(f.turnWrites.length, 0, "a model result cannot bypass the history-tail check");
    await act(async () => tail.done());
    assert.equal(f.turnWrites.length, 1);
    const start = required(f.turnWrites[0]);
    assert.equal(start.action, "start");
    assert.deepEqual(start.request, { ...interactiveScopeOf(standalone), request_id: start.request.request_id,
      text: message, model_option_ref: null, question_ui: true });
    assert.ok(f.findButton(title)?.querySelector("svg.lucide-message-circle"));
    assert.ok(f.findButton(parent.title)?.querySelector("svg.lucide-folder-open"));
    await f.click("对话工作台");
    assert.equal(f.draft().value, "");

    await f.click("在子项目中开始新对话");
    assert.equal(f.doc.querySelector(".next-page-header strong")?.textContent, "子项目 / 新对话");
    assert.match(f.findButton("添加附件")?.title ?? "", /项目中选择或新建会话/);
    assert.equal(f.doc.activeElement, f.draft());
    assert.equal(f.creates.length, 1, "opening the project draft must not persist an empty session");
    await f.click("选择模型：默认对话模型");
    await f.click("备用对话模型");
    await f.type("限定在子项目内");
    await f.click("发送消息");
    const scoped = required(f.rows[1]);
    assert.equal(scoped.project_id, child.project_id);
    assert.equal(scoped.logical_project, false);
    assert.equal(scoped.title, "限定在子项目内");
    const scopedTurn = required(f.turnWrites[1]);
    assert.equal(scopedTurn.action, "start");
    assert.deepEqual(scopedTurn.request, { ...interactiveScopeOf(scoped), request_id: scopedTurn.request.request_id,
      text: scoped.title, model_option_ref: alternateRef, question_ui: true });
    assert.equal(f.findButton(scoped.title)?.closest("ul")?.getAttribute("aria-label"), child.title);
    assert.equal(f.creates.length, 2);
    assert.equal(f.turnWrites.length, 2);
  } finally { await f.close(); }
});

test("unconfirmed creation cannot duplicate a conversation; exact receipt recovery preserves the unsent draft", async () => {
  const f = await fixture();
  f.hooks.create = async () => { throw new DesktopRuntimeError("conversation.framework.session_create_unknown", ""); };
  f.hooks.pageRecovery = true;
  try {
    await f.start();
    await f.click("在子项目中开始新对话");
    await f.type("同名会话的原消息");
    await f.click("发送消息");
    const created = required(f.rows[0]);
    f.rows.push(session(99, created.title, parent.project_id));
    assert.equal(f.findButton("发送消息")?.disabled, true);
    assert.equal(f.findButton("在父项目中开始新对话")?.disabled, true);
    await act(async () => { f.submit(); });
    await f.click("核对原操作");
    assert.equal(f.creates.length, 1);
    assert.equal(f.turnWrites.length, 0);
    assert.equal(f.draft().value, created.title);

    f.hooks.receipt = created;
    await f.click("核对原操作");
    assert.deepEqual(f.receipts, [{ session: f.creates[0] }, { session: f.creates[0] }]);
    assert.deepEqual(f.scopedLists, [[null, child.project_id], ["receipt-page", child.project_id]]);
    assert.deepEqual(f.catalogReads, [interactiveScopeOf(created)]);
    assert.equal(f.draft().value, created.title);
    assert.equal(f.findButton("核对原操作"), undefined);
    assert.equal(f.turnWrites.length, 0, "checking an original create receipt is read-only");
    await f.click("发送消息");
    assert.equal(f.creates.length, 1);
    assert.equal(required(f.turnWrites[0]).request.conversation_id, created.session.conversation_id);
  } finally { await f.close(); }
});

test("a changed scoped default does not silently send the first message to a different model", async () => {
  const f = await fixture();
  f.hooks.catalog = async () => ({ ...options, default_model_option_ref: alternateRef });
  try {
    await f.start();
    await f.type("保留待发送的消息");
    await f.click("发送消息");
    assert.equal(f.creates.length, 1);
    assert.deepEqual(f.turnWrites, []);
    assert.equal(f.draft().value, "保留待发送的消息");
    assert.ok(f.findButton("选择模型：备用对话模型"));
    assert.match(f.doc.body.textContent ?? "", /可用模型已变化，已保留原消息/u);
  } finally { await f.close(); }
});

test("leaving an in-flight first create transfers its draft without later sending or replacing the user's selection", async () => {
  const f = await fixture();
  const creating = deferred();
  f.hooks.create = async (row) => { await creating.promise; return row; };
  const other = session(28, "正在查看的会话", parent.project_id);
  f.rows.push(other);
  try {
    await f.start();
    await f.type("暂缓发送");
    await f.click("发送消息");
    await f.click(other.title);
    await act(async () => creating.done());
    assert.equal(f.doc.querySelector(".next-page-header strong")?.textContent, other.title);
    assert.deepEqual(f.turnWrites, []);
    await f.click("暂缓发送");
    assert.equal(f.draft().value, "暂缓发送");
    assert.deepEqual(f.turnWrites, []);
    assert.equal(f.creates.length, 1);
  } finally { await f.close(); }
});
