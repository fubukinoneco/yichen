import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { test } from "node:test";
import { act } from "react";
import { InteractiveConversationProvider, InteractiveWorkbenchPage, InteractiveWorkbenchSidebar } from "../src/modules/conversation/interactive-workbench.js";
import { interactiveConversationRuntime, type InteractiveApprovalDecision, type InteractiveDirectoryOperation, type InteractiveEvent, type InteractiveProject, type InteractiveProjectCommand, type InteractiveSession, type InteractiveSessionCommand, type InteractiveTurnCommand } from "../src/platform/interactive-conversation-runtime.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import { interactiveScheduleRuntime } from "../src/platform/interactive-schedule-runtime.js";
import { interactiveMutationUnconfirmed } from "../src/modules/conversation/interactive-session-state.js";

// These in-process fixtures supply the injected event reader, not desktop history IPC.
const { readHistory: _desktopHistory, ...eventFixtureRuntime } = interactiveConversationRuntime;

test("known command refusals never wait for a lost transport response", () => {
  for (const suffix of ["session_busy", "revision_conflict", "session_conflict", "outcome_unknown", "turn_busy",
    "continuation_pending", "queue_entry_interrupted", "turn_compacting", "model_unavailable", "runtime_unavailable",
    "queue_paused", "queue_entry_missing", "request_invalid", "session_not_found", "access_denied", "owner_stale", "approval_expired"]) {
    assert.equal(interactiveMutationUnconfirmed(new DesktopRuntimeError("llm.interactive." + suffix, "")), false, suffix);
  }
  assert.equal(interactiveMutationUnconfirmed(new Error("connection lost")), true);
});

function required<T>(value: T | null | undefined): T {
  assert.ok(value !== null && value !== undefined);
  return value;
}
const id = (value: number) => value.toString(16).padStart(32, "0");
const project = (value: number, title: string, parent: number | null): InteractiveProject => ({
  project_id: id(value), title, revision: 1, created_at_unix_ms: 1, updated_at_unix_ms: 1, has_directory: true,
  parent_project_id: parent === null ? null : id(parent),
  capabilities: { create_project: parent === null, create_session: true, rename: true, delete: true },
});
const session = (value: number, title: string, scope: number, logical = false): InteractiveSession => ({
  project_id: id(scope), logical_project: logical, owner_epoch: 1, permission_mode: "user_approval",
  session: { authority: "workbench", source_workspace_id: "workspace", conversation_id: id(value) }, target: { kind: "workbench" },
  title, state: "open", revision: 1, created_at_unix_ms: 1, updated_at_unix_ms: 1,
  capabilities: { send: true, rename: true, close: true },
});

test("the production sidebar loads original file backups only when expanded and saves a scoped copy", { timeout: 5_000 }, async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://validation.invalid/", pretendToBeVisual: true });
  const doc = dom.window.document as Document;
  const globals = { window: dom.window, document: doc, IS_REACT_ACT_ENVIRONMENT: true };
  const previous = Object.keys(globals).map((name) => [name, Object.getOwnPropertyDescriptor(globalThis, name)] as const);
  for (const [name, value] of Object.entries(globals)) Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  const { createRoot } = await import("react-dom/client");
  const react = createRoot(required(doc.getElementById("root")));
  const parent = project(1, "备份项目", null);
  const selected = session(11, "备份会话", 1);
  const scope = { project_id: selected.project_id, conversation_id: selected.session.conversation_id };
  const backup = { backup_ref: "a".repeat(64), relative_file: "docs/original.txt",
    original_sha256: "b".repeat(64), size_bytes: 32, saved_at_unix_ms: 1 };
  const reads: Array<[typeof scope, string | undefined]> = [];
  const exports: Array<{ scope: typeof scope; backupRef: string; requestId: string }> = [];
  const runtime: typeof interactiveConversationRuntime = {
    ...eventFixtureRuntime,
    listProjects: async () => ({ projects: [parent], nextCursor: null }),
    listSessions: async () => ({ sessions: [selected], nextCursor: null }),
    modelOptions: async () => ({ default_model_option_ref: null, options: [], settings_revision: 1, catalog_revision: 1 }),
    readAgents: async () => ({ self: { agent_uid: id(40), role: "general", state: "idle", turn_id: null }, children: [], peers: [], managerUid: null, remaining: 0, nextCursor: null }),
    readEvents: async (_scope, after) => ({ events: [], nextSequence: after, hasMore: false, tailIncomplete: false, retryAfterMs: null }),
    inspector: {
      projectUsage: async () => { throw new Error("No project usage fixture"); },
      listBackups: async (target, before) => { reads.push([target, before]); return { backups: [backup], next_before: null }; },
      exportBackup: async (target, backupRef, requestId) => {
        exports.push({ scope: target, backupRef, requestId });
        return { request_id: requestId, status: "saved", display_name: "saved-copy.txt", size_bytes: backup.size_bytes };
      },
    },
  };
  const button = (label: string, region: ParentNode = doc) => required([...region.querySelectorAll<HTMLButtonElement>("button")]
    .find((item) => (item.getAttribute("aria-label") ?? item.textContent?.trim()) === label));
  const click = (label: string, region?: ParentNode) => act(async () => button(label, region).click());
  try {
    await act(async () => react.render(<InteractiveConversationProvider active workspaceId="workspace" runtime={runtime}>
      <InteractiveWorkbenchSidebar /><InteractiveWorkbenchPage localAvailable />
    </InteractiveConversationProvider>));
    await click("收起会话侧栏");
    await click(selected.title);
    assert.deepEqual(reads, []);
    await click("会话侧栏");
    const sidebar = required(doc.querySelector('aside[aria-label="会话侧栏"]'));
    const backups = required(sidebar.querySelector('section[aria-label="原文件备份"]'));
    const details = required(backups.querySelector("details"));
    assert.equal(details.open, false);
    assert.deepEqual(reads, []);
    await act(async () => {
      required(details.querySelector("summary")).click();
      await new Promise((resolve) => dom.window.setTimeout(resolve, 0));
    });
    assert.deepEqual(reads, [[scope, undefined]]);
    assert.equal(backups.querySelector("li strong")?.textContent, backup.relative_file);
    await click("另存副本", backups);
    assert.equal(exports.length, 1);
    const requestId = required(exports[0]).requestId;
    assert.match(requestId, /^[0-9a-f]{32}$/u);
    assert.deepEqual(exports, [{ scope, backupRef: backup.backup_ref, requestId }]);
    assert.equal(backups.querySelector('[role="status"]')?.textContent, "已保存 saved-copy.txt");
  } finally {
    await act(async () => react.unmount());
    dom.window.close();
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
  }
});

test("the final-summary branch command retains its exact boundary and opens the confirmed subproject session", { timeout: 5_000 }, async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://validation.invalid/", pretendToBeVisual: true });
  const doc = dom.window.document as Document;
  const globals = { window: dom.window, document: doc, IS_REACT_ACT_ENVIRONMENT: true };
  const previous = Object.keys(globals).map((name) => [name, Object.getOwnPropertyDescriptor(globalThis, name)] as const);
  for (const [name, value] of Object.entries(globals)) Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  const { createRoot } = await import("react-dom/client");
  const react = createRoot(required(doc.getElementById("root")));
  const parent = project(1, "Parent project", null);
  const child = project(2, "Child project", 1);
  const source = { ...session(11, "Source conversation", 2), can_branch: true as const };
  const branch = { ...session(12, "Branched conversation", 2), can_branch: true as const };
  const boundary = { turn_id: id(20), turn_epoch: id(21), final_item_id: id(22) };
  const { turn_id, turn_epoch, final_item_id } = boundary;
  const events: InteractiveEvent[] = [
    { kind: "item.completed", sequence: 1, eventId: id(31), payload: { turn_id, turn_epoch, item_id: id(23), item_type: "user_message", text: "original question" } },
    { kind: "item.completed", sequence: 2, eventId: id(32), payload: { turn_id, turn_epoch, item_id: id(24), item_type: "assistant_message", channel: "commentary", text: "progress only" } },
    { kind: "item.completed", sequence: 3, eventId: id(33), payload: { turn_id, turn_epoch, item_id: final_item_id, item_type: "assistant_message", text: "confirmed summary" } },
    { kind: "turn.state", sequence: 4, eventId: id(34), payload: { ...boundary, state: "completed", code: null, working_ms: 1000 } },
    { kind: "turn.state", sequence: 5, eventId: id(35), payload: { turn_id: id(25), turn_epoch: id(26), state: "waiting_model", code: null } },
  ];
  let committed = false;
  const commands: InteractiveSessionCommand[] = [];
  const receipts: InteractiveDirectoryOperation[] = [];
  const runtime: typeof interactiveConversationRuntime = {
    ...eventFixtureRuntime,
    listProjects: async () => ({ projects: [parent, child], nextCursor: null }),
    listSessions: async () => ({ sessions: committed ? [source, branch] : [source], nextCursor: null }),
    modelOptions: async () => ({ default_model_option_ref: null, options: [], settings_revision: 1, catalog_revision: 1 }),
    readAgents: async () => ({ self: { agent_uid: id(40), role: "general", state: "idle", turn_id: null }, children: [], peers: [], managerUid: null, remaining: 0, nextCursor: null }),
    readEvents: async (ref, after) => {
      const rows = ref.conversation_id === source.session.conversation_id ? events.slice(after) : [];
      return { events: rows, nextSequence: after + rows.length, hasMore: false, tailIncomplete: false, retryAfterMs: null };
    },
    mutateSession: async (command) => {
      commands.push(command);
      if (commands.length === 1) throw new DesktopRuntimeError("conversation.framework.branch_result_unknown", "");
      committed = true;
      return branch;
    },
    readDirectoryReceipt: async (operation) => { receipts.push(operation); return { status: "unknown" }; },
  };
  function button(label: string) {
    return required([...doc.querySelectorAll<HTMLButtonElement>("button")].find((item) =>
      (item.getAttribute("aria-label") ?? item.textContent?.trim()) === label && item.closest("[hidden]") === null));
  }
  const click = (label: string) => act(async () => button(label).click());
  try {
    await act(async () => react.render(<InteractiveConversationProvider active workspaceId="workspace" runtime={runtime} scheduleRuntime={undefined}>
      <InteractiveWorkbenchSidebar /><InteractiveWorkbenchPage localAvailable />
    </InteractiveConversationProvider>));
    await click(source.title);
    assert.equal(doc.querySelectorAll('[aria-label="从这里创建分支"]').length, 1, "progress text never exposes the action");
    await click("从这里创建分支");
    const first = required(commands[0]);
    assert.equal(first.action, "branch");
    assert.deepEqual(first.request, { mutation_id: first.request.mutation_id, project_id: child.project_id,
      source: { project_id: child.project_id, conversation_id: source.session.conversation_id, owner_epoch: source.owner_epoch, ...boundary } });
    assert.match(doc.querySelector(".interactive-branch-notice")?.textContent ?? "", /分支创建结果未确认/u);
    await click("核对原操作");
    assert.deepEqual(receipts, [{ session: first }]);
    assert.equal(commands.length, 1);
    await click("继续创建原分支");
    assert.deepEqual(commands, [first, first]);
    assert.equal(button(branch.title).getAttribute("aria-current"), "page");
    assert.equal(button(branch.title).closest("ul")?.getAttribute("aria-label"), child.title);
    assert.equal(doc.querySelector(".interactive-branch-notice"), null);
  } finally {
    await act(async () => react.unmount());
    dom.window.close();
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
  }
});

test("project folder menu stages explicit native picks, supports independent removal and shows the committed count", { timeout: 5_000 }, async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://validation.invalid/", pretendToBeVisual: true });
  const doc = dom.window.document as Document;
  Object.defineProperties(dom.window.HTMLDialogElement.prototype, {
    showModal: { configurable: true, value(this: HTMLDialogElement) { this.open = true; } },
    close: { configurable: true, value(this: HTMLDialogElement) { this.open = false; } },
  });
  const globals = { window: dom.window, document: doc, IS_REACT_ACT_ENVIRONMENT: true };
  const previous = Object.keys(globals).map((name) => [name, Object.getOwnPropertyDescriptor(globalThis, name)] as const);
  for (const [name, value] of Object.entries(globals)) Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  const { createRoot } = await import("react-dom/client");
  const react = createRoot(required(doc.getElementById("root")));
  const first = { grant_ref: id(5), display_path: "D:\\test\\first" };
  const initial = project(1, "设置夹具", null);
  const paths = [first.display_path, "D:\\test\\second", "D:\\test\\third"];
  let current: InteractiveProject = { ...initial, directory_display_path: first.display_path, directories: [first],
    capabilities: { ...initial.capabilities, set_directories: true } };
  const picked = new Map<string, string>();
  const selectionRequests: string[] = [];
  const changes: InteractiveProjectCommand[] = [];
  let failSave = true;
  const runtime: typeof interactiveConversationRuntime = {
    ...interactiveConversationRuntime, draftModelOptions: async () => ({ default_model_option_ref: null, options: [], settings_revision: 1, catalog_revision: 1 }),
    listProjects: async () => ({ projects: [current], nextCursor: null }), listSessions: async () => ({ sessions: [], nextCursor: null }),
    selectProjectDirectory: async ({ request_id, project_id }) => {
      assert.equal(project_id, initial.project_id);
      selectionRequests.push(request_id);
      const display_path = required(paths[selectionRequests.length - 1]);
      if (selectionRequests.length === 1) return { request_id, status: "cancelled", directory_selection_ref: null, display_path: null };
      const directory_selection_ref = id(20 + selectionRequests.length);
      picked.set(directory_selection_ref, display_path);
      return { request_id, status: "selected", directory_selection_ref, display_path };
    },
    mutateProject: async (change) => {
      changes.push(change);
      assert.equal(change.action, "directory.update");
      assert.equal(change.request.project_id, initial.project_id);
      assert.equal(change.request.expected_revision, current.revision);
      if (failSave) {
        failSave = false;
        throw new DesktopRuntimeError("conversation.framework.project_directory_write_failed", "");
      }
      const directories = [...(current.directories ?? []).filter((item) => change.request.retain_grant_refs.includes(item.grant_ref)),
        ...change.request.directory_selection_refs.map((ref, index) => ({ grant_ref: id(30 + index), display_path: required(picked.get(ref)) }))];
      current = { ...current, directories, has_directory: directories.length > 0,
        directory_display_path: directories[0]?.display_path ?? null, revision: current.revision + 1 };
      return current;
    },
  };
  const button = (name: string, root: ParentNode = doc) => required([...root.querySelectorAll<HTMLButtonElement>("button")]
    .find((item) => (item.getAttribute("aria-label") ?? item.textContent?.trim()) === name));
  const click = (name: string, root?: ParentNode) => act(async () => button(name, root).click());
  async function openSettings() {
    await act(async () => button(initial.title).dispatchEvent(new dom.window.MouseEvent("contextmenu", { bubbles: true, cancelable: true })));
    await click("设置项目文件夹", required(doc.querySelector('[role="menu"]')));
    return required(doc.querySelector('dialog[aria-label="设置项目文件夹"]'));
  }
  const folderInfo = () => required(doc.querySelector('[aria-label="已授权文件夹列表"]'));
  const visiblePaths = (element: ParentNode) => [...element.querySelectorAll("li code")].map((item) => item.textContent);
  try {
    await act(async () => react.render(<InteractiveConversationProvider active workspaceId="workspace" runtime={runtime}>
      <InteractiveWorkbenchSidebar /><InteractiveWorkbenchPage localAvailable />
    </InteractiveConversationProvider>));
    let dialog = await openSettings();
    assert.deepEqual(visiblePaths(dialog), [first.display_path]);
    await click("添加文件夹", dialog);
    assert.deepEqual(visiblePaths(dialog), [first.display_path]);
    assert.equal(button("确认", dialog).disabled, true);
    await click("添加文件夹", dialog);
    await click("添加文件夹", dialog);
    assert.deepEqual(visiblePaths(dialog), paths);
    assert.deepEqual(visiblePaths(folderInfo()), [first.display_path]);
    assert.equal(changes.length, 0);
    await click("确认", dialog);
    assert.match(dialog.textContent ?? "", /未保存文件夹设置，原授权保留。可重试。/u);
    assert.deepEqual(visiblePaths(dialog), paths);
    assert.deepEqual(visiblePaths(folderInfo()), [first.display_path]);
    await click("确认", dialog);
    assert.deepEqual(changes[0], changes[1], "retry preserves the same mutation and native selections");
    assert.match(folderInfo().textContent ?? "", /3 个可查看的文件夹/u);
    assert.deepEqual(visiblePaths(folderInfo()), paths);
    assert.equal(new Set(selectionRequests).size, 3);
    assert.doesNotMatch(JSON.stringify(changes), /D:/u);
    dialog = await openSettings();
    await click("移除文件夹 2", dialog);
    await click("确认", dialog);
    assert.deepEqual(visiblePaths(folderInfo()), [paths[0], paths[2]]);
    dialog = await openSettings();
    await click("移除文件夹 1", dialog);
    await click("移除文件夹 1", dialog);
    await click("确认", dialog);
    assert.match(folderInfo().textContent ?? "", /0 个可查看的文件夹/u);
    assert.deepEqual(visiblePaths(folderInfo()), []);
    assert.equal(changes.length, 4);
  } finally {
    await act(async () => react.unmount());
    dom.window.close();
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
  }
});

test("the shared conversation surface nests authorized rows, uses keyboard menus and keeps a scoped inspector", { timeout: 5_000 }, async () => {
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
  const react = createRoot(required(doc.getElementById("root")));
  const parent = { ...project(1, "父项目", null), directory_display_path: "D:\\fixture\\parent" };
  const child = { ...project(2, "子项目", 1), directory_display_path: "D:\\fixture\\child" };
  const nested = session(11, "子项目会话", 2);
  const sibling = session(12, "父项目会话", 1);
  const agentReads: string[] = [];
  let currentAgentState: "idle" | "unknown" = "idle";
  const browserReads: string[] = [];
  const writes: InteractiveSessionCommand[] = [];
  const receiptReads: InteractiveDirectoryOperation[] = [];
  const catalogReads: string[] = [];
  const eventReads: string[] = [];
  const turnWrites: InteractiveTurnCommand[] = [];
  let refusal: string | null = null;
  const approvalDecisions: InteractiveApprovalDecision[] = [];
  const hostApproval = { approval_id: id(53), action_sha256: "c".repeat(64), permission_revision: "d".repeat(64),
    action: "process.control", ref: null, expires_at_unix_ms: Date.now() + 60_000, mode: "user_approval" as const,
    preview: { operation: "run_unsandboxed_command", command: "Write-Output 'host-command-fixture'" } };
  let committed = false;
  let turnReceiptAvailable = false;
  let deleteRefusal: string | null = null;
  let missingSibling = false;
  let nestedListed = true;
  let directoryOffline = false;
  const projectWrites: InteractiveProjectCommand[] = [];
  let hostApprovalAvailable = false;
  let markApprovalRead: (() => void) | undefined;
  const approvalRead = new Promise<void>((resolve) => { markApprovalRead = resolve; });
  let opened = 0;
  const runtime: typeof interactiveConversationRuntime = {
    ...eventFixtureRuntime,
    listProjects: async () => ({ projects: [child, project(3, "无效深度", 2), parent], nextCursor: null }),
    listSessions: async (_cursor, projectId) => {
      if (directoryOffline) throw new Error("offline");
      const rows = [...(nestedListed ? [nested] : []), ...(missingSibling ? [] : [sibling]), session(13, "独立会话", 4, true), session(14, "不可扁平化", 3)];
      return { sessions: projectId == null ? rows : rows.filter((row) => row.project_id === projectId), nextCursor: null };
    },
    readEvents: async (scope, after) => {
      eventReads.push(scope.conversation_id);
      const command = turnWrites.at(-1);
      const receipt = turnReceiptAvailable && command?.action === "start" && scope.conversation_id === command.request.conversation_id && after === 0 ? {
        kind: "turn.command" as const, sequence: 1, eventId: id(21), payload: {
          action: "start" as const, disposition: "accepted" as const, request_id: command.request.request_id, request_sha256: "a".repeat(64),
          turn_id: id(22), turn_epoch: id(23), text: command.request.text, model_option_ref: "main", attachment_ids: [],
        },
      } : null;
      const events: InteractiveEvent[] = receipt === null ? [] : [receipt];
      if (scope.conversation_id === nested.session.conversation_id && hostApprovalAvailable) {
        if (after < 2) {
          events.push({ kind: "approval.requested", eventId: id(54), sequence: 2, payload: hostApproval });
          markApprovalRead?.();
        }
        if (after < 3 && approvalDecisions.length > 0) events.push({ kind: "approval.resolved", eventId: id(55), sequence: 3,
          payload: { approval_id: hostApproval.approval_id, action_sha256: hostApproval.action_sha256,
            permission_revision: hostApproval.permission_revision, status: "denied" } });
      }
      return { events, nextSequence: events.at(-1)?.sequence ?? after, hasMore: false, tailIncomplete: false, retryAfterMs: null };
    },
    resolveApproval: async (decision) => {
      approvalDecisions.push(decision);
      return { approval_id: decision.approval_id, action_sha256: decision.action_sha256,
        permission_revision: decision.permission_revision, status: "denied" };
    },
    modelOptions: async (scope) => {
      catalogReads.push(scope.conversation_id);
      return { default_model_option_ref: "main", settings_revision: 1, catalog_revision: 1, options: [
        { model_option_ref: "main", display_name: "验证模型", operations: ["chat"], capabilities: [], health: "healthy", selectable: true, enabled: true },
      ] };
    },
    turn: async (command) => { turnWrites.push(command); throw new DesktopRuntimeError(refusal ?? "llm.interactive.response_unconfirmed", ""); },
    mutateProject: async (command) => { projectWrites.push(command); throw new Error("response lost"); },
    mutateSession: async (operation) => { writes.push(operation); throw new DesktopRuntimeError(deleteRefusal ?? "conversation.framework.deletion_result_unknown", ""); },
    readDirectoryReceipt: async (operation) => {
      receiptReads.push(operation);
      if (committed && "session" in operation && operation.session.action === "delete" &&
        operation.session.request.conversation_id === nested.session.conversation_id) {
        nestedListed = false;
        return { status: "committed", project_id: child.project_id, conversation_id: nested.session.conversation_id };
      }
      return { status: "unknown" };
    },
    readAgents: async (scope) => {
      agentReads.push(scope.conversation_id);
      return {
        self: { agent_uid: id(32), display_name: "此会话本身", role: "general", state: currentAgentState, turn_id: null }, managerUid: null,
        children: [{ agent_uid: id(33), display_name: "云岫", role: "research", state: "running", turn_id: id(38) },
          { agent_uid: id(34), display_name: "林深", role: "execution", state: "completed", turn_id: null },
          { agent_uid: id(36), display_name: "星池", role: "general", state: "unknown", turn_id: null }],
        peers: [{ agent_uid: id(35), role: "vision", state: "running", turn_id: id(39) }], remaining: 0, nextCursor: null,
      };
    },
  };
  const button = (label: string, region: ParentNode = doc) => required([...region.querySelectorAll<HTMLButtonElement>("button")]
    .find((item) => (item.getAttribute("aria-label") ?? item.textContent?.trim()) === label && item.closest("[hidden]") === null));
  const click = (target: HTMLButtonElement) => act(async () => target.click());
  const keys = (target: Element, key: string, shiftKey = false) => act(async () =>
    target.dispatchEvent(new dom.window.KeyboardEvent("keydown", { key, shiftKey, bubbles: true, cancelable: true })));
  const menu = () => required(doc.querySelector('[role="menu"]'));
  const labels = () => [...menu().querySelectorAll('[role="menuitem"]')].map((item) => item.textContent);
  try {
    await act(async () => react.render(<InteractiveConversationProvider active workspaceId="workspace" runtime={runtime}
      scheduleRuntime={{ ...interactiveScheduleRuntime, directory: async () => ({ schedules: [], warning: null }) }}>
      <InteractiveWorkbenchSidebar plugins={[{ id: "plugin", title: "验证插件", open: () => { opened += 1; } }]} />
      <InteractiveWorkbenchPage localAvailable
        renderFiles={(entry) => <p>{entry.session.conversation_id} 文件投影</p>}
        renderBrowser={(entry) => { browserReads.push(entry.conversation_id); return <p>原生浏览器投影</p>; }} />
    </InteractiveConversationProvider>));
    const tree = required(doc.querySelector('[aria-label="项目与会话"]'));
    const nestedList = required(tree.querySelector('ul[aria-label="子项目"]'));
    assert.equal(button("子项目会话").closest("ul"), nestedList);
    assert.equal(button("父项目会话").closest("ul")?.getAttribute("aria-label"), parent.title);
    assert.equal(button("独立会话").closest("ul"), tree);
    assert.doesNotMatch(tree.textContent ?? "", /无效深度|不可扁平化/u);
    assert.equal(tree.querySelectorAll('button[title="重命名会话"],button[title="删除项目"]').length, 0);
    assert.deepEqual({ catalogReads, eventReads, turnWrites }, { catalogReads: [], eventReads: [], turnWrites: [] });

    const projectRow = button(parent.title);
    projectRow.focus();
    await keys(projectRow, "F10", true);
    assert.deepEqual(labels(), ["新建会话", "新建子项目", "重命名项目", "删除项目"]);
    assert.equal(doc.activeElement, button("新建会话", menu()));
    await keys(doc.activeElement, "ArrowDown");
    assert.equal(doc.activeElement, button("新建子项目", menu()));
    await keys(doc.activeElement, "Escape");
    assert.equal(doc.querySelector('[role="menu"]'), null);
    assert.equal(doc.activeElement, projectRow);

    await act(async () => button(child.title).dispatchEvent(new dom.window.MouseEvent("contextmenu", { bubbles: true, cancelable: true })));
    assert.deepEqual(labels(), ["新建会话", "重命名项目", "删除项目"]);
    await keys(button("新建会话", menu()), "Escape");
    await click(projectRow);
    assert.equal(tree.querySelector('ul[aria-label="子项目"]'), null);
    await click(projectRow);

    const plugin = button("插件");
    assert.equal(plugin.getAttribute("aria-expanded"), "false");
    await click(plugin);
    await click(button("验证插件"));
    assert.equal(opened, 1);
    assert.equal(plugin.getAttribute("aria-expanded"), "false");

    await click(button(nested.title));
    assert.deepEqual(catalogReads, [nested.session.conversation_id]);
    assert.deepEqual(eventReads, [nested.session.conversation_id]);
    assert.equal(turnWrites.length, 0);
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
    assert.deepEqual(agentReads, [nested.session.conversation_id]);
    const info = required(doc.querySelector('[aria-label="本会话智能体活动"]'));
    const folders = required(doc.querySelector('[aria-label="已授权文件夹列表"]'));
    assert.match(folders.textContent ?? "", /1 个可查看的文件夹/u);
    assert.equal(folders.querySelector("li")?.textContent, child.directory_display_path);
    assert.ok(!folders.textContent?.includes(parent.directory_display_path));
    assert.match(info.querySelector("header")?.textContent ?? "", /会话：空闲/u);
    assert.match(info.textContent ?? "", /活跃云岫研究智能体运行中已完成林深执行智能体已完成/u);
    const uncertain = required(info.querySelector('[aria-label="结果未确认的智能体"]'));
    assert.match(uncertain.textContent ?? "", /星池通用智能体结果未确认/u);
    assert.doesNotMatch(uncertain.textContent ?? "", /运行中|已完成|失败|已停止/u);
    assert.doesNotMatch(info.querySelector('[aria-label="活跃智能体"]')?.textContent ?? "", /星池/u);
    assert.doesNotMatch(info.querySelector('[aria-label="已完成智能体"]')?.textContent ?? "", /星池/u);
    assert.doesNotMatch(info.textContent ?? "", /此会话本身|主智能体|视觉智能体|[0-9a-f]{32}/u);
    currentAgentState = "unknown";
    await click(button("刷新智能体活动", info));
    assert.deepEqual(agentReads, [nested.session.conversation_id, nested.session.conversation_id]);
    assert.match(info.querySelector("header")?.textContent ?? "", /会话：结果未确认/u);
    assert.equal(writes.length, 0);

    const split = required(doc.querySelector('[role="separator"]'));
    const width = Number(split.getAttribute("aria-valuenow"));
    await keys(split, "ArrowLeft");
    assert.equal(Number(split.getAttribute("aria-valuenow")), width + 16);
    await click(button("添加侧栏页签"));
    assert.deepEqual(labels(), ["文件", "浏览器"]);
    await click(button("文件", menu()));
    assert.match(doc.querySelector('[data-view="files"]')?.textContent ?? "", /文件投影/u);
    await click(button("添加侧栏页签"));
    await click(button("浏览器", menu()));
    assert.deepEqual([...new Set(browserReads)], [nested.session.conversation_id]);
    const renderedBeforeCollapse = browserReads.length;
    await click(button("收起会话侧栏"));
    assert.equal(doc.querySelector('aside[aria-label="会话侧栏"]'), null);
    await click(button("会话侧栏"));
    assert.match(doc.querySelector('[data-view="browser"]')?.textContent ?? "", /原生浏览器投影/u);
    assert(browserReads.length > renderedBeforeCollapse);
    assert.deepEqual([...new Set(browserReads)], [nested.session.conversation_id]);

    const conversation = () => required(doc.querySelector<HTMLElement>(`section[aria-label="${nested.title}"]`));
    assert.equal(conversation().querySelector('button[aria-label="刷新会话和模型目录"]'), null);
    assert.doesNotMatch(conversation().textContent ?? "", /不使用插件/u);
    const draft = () => required(conversation().querySelector("textarea"));
    await act(async () => {
      const setValue = required(Object.getOwnPropertyDescriptor(dom.window.HTMLTextAreaElement.prototype, "value")?.set);
      setValue.call(draft(), "待核对消息");
      draft().dispatchEvent(new dom.window.Event("input", { bubbles: true }));
    });
    for (const reason of ["session_busy", "revision_conflict", "outcome_unknown"]) {
      refusal = "llm.interactive." + reason;
      await click(button("发送消息", conversation()));
      assert.equal(draft().value, "待核对消息");
      assert.equal(button("发送消息", conversation()).disabled, false);
      assert.equal(button("新建项目").disabled, false);
    }
    refusal = null;
    await click(button("发送消息", conversation()));
    await click(button("核对发送状态", conversation()));
    await click(button("已核对，解除等待", conversation()));
    assert.equal(draft().value, "待核对消息");
    assert.equal(turnWrites.length, 4, "read and release must not replay the send");
    turnWrites.length = 0;
    await click(button("发送消息", conversation()));
    const original = required(turnWrites[0]);
    assert.equal(original.action, "start");
    assert.equal(original.request.text, "待核对消息");
    assert.equal("without_plugins" in original.request, false);
    assert.match(conversation().querySelector('[role="alert"]')?.textContent ?? "", /结果未确认.*避免重复发送/u);
    const beforeReturn = { catalogs: catalogReads.length, events: eventReads.length };

    await click(button(sibling.title));
    await click(button(nested.title));
    const switched = [sibling.session.conversation_id, nested.session.conversation_id];
    assert.deepEqual(catalogReads.slice(beforeReturn.catalogs), switched);
    assert.deepEqual(eventReads.slice(beforeReturn.events), switched);
    assert.equal(draft().value, original.request.text, "returning before confirmation retains the draft");
    assert.deepEqual(turnWrites, [original]);

    turnReceiptAvailable = true;
    await act(async () => {
      dom.window.dispatchEvent(new dom.window.Event("focus"));
      await new Promise((resolve) => dom.window.setTimeout(resolve, 0));
    });
    assert.deepEqual(catalogReads.slice(beforeReturn.catalogs), [...switched, nested.session.conversation_id]);
    assert.deepEqual(eventReads.slice(beforeReturn.events), [...switched, nested.session.conversation_id]);
    assert.equal(conversation().querySelector('[role="alert"]'), null);
    assert.equal(draft().value, "", "the original receipt, not a write retry, clears the draft");
    assert.deepEqual(turnWrites, [original]);
    assert.deepEqual(writes, []);

    const beforeSchedules = { catalogs: catalogReads.length, events: eventReads.length };
    await click(button("定时任务"));
    assert.equal(conversation().closest("[hidden]") !== null, true);
    assert.equal(catalogReads.length, beforeSchedules.catalogs);
    assert.equal(eventReads.length, beforeSchedules.events);
    await click(button("返回会话"));
    assert.deepEqual(catalogReads.slice(beforeSchedules.catalogs), [nested.session.conversation_id]);
    assert.deepEqual(eventReads.slice(beforeSchedules.events), [nested.session.conversation_id]);
    assert.deepEqual(turnWrites, [original]);

    hostApprovalAvailable = true;
    await act(async () => {
      dom.window.dispatchEvent(new dom.window.Event("focus"));
      await approvalRead;
    });
    const approvalCard = required(conversation().querySelector('[aria-label="操作审批"]'));
    assert.match(approvalCard.querySelector("p")?.textContent ?? "", /在沙盒外运行命令/u);
    assert.match(approvalCard.textContent ?? "", /Windows 帐户能访问.*网络资源，可能修改文件/u);
    const approvalDetails = required(approvalCard.querySelector("details"));
    assert.equal(approvalDetails.open, false);
    assert.match(approvalDetails.textContent ?? "", /host-command-fixture/u);
    assert.deepEqual(approvalDecisions, []);
    await click(button("拒绝", approvalCard));
    assert.deepEqual(approvalDecisions, [{ project_id: child.project_id, conversation_id: nested.session.conversation_id,
      approval_id: hostApproval.approval_id, action_sha256: hostApproval.action_sha256,
      permission_revision: hostApproval.permission_revision, decision: "deny" }]);
    assert.equal(approvalCard.getAttribute("data-settled"), "true");
    assert.match(approvalCard.querySelector('[role="status"]')?.textContent ?? "", /已拒绝/u);
    assert.deepEqual(turnWrites, [original]);

    await keys(button(nested.title), "F10", true);
    await click(button("删除会话", menu()));
    const dialog = required(doc.querySelector("dialog"));
    await click(button("删除", dialog));
    assert.equal(writes.length, 1);
    assert.equal(button("新建项目").disabled, false);
    assert.equal(button("新对话").disabled, false);
    await keys(button(sibling.title), "F10", true);
    assert.equal(button("重命名会话", menu()).disabled, false);
    await keys(button("重命名会话", menu()), "Escape");
    await click(button(sibling.title));
    const other = required(doc.querySelector<HTMLElement>(`section[aria-label="${sibling.title}"]`));
    const otherDraft = required(other.querySelector("textarea"));
    assert.equal(otherDraft.disabled, false);
    await act(async () => {
      required(Object.getOwnPropertyDescriptor(dom.window.HTMLTextAreaElement.prototype, "value")?.set).call(otherDraft, "另一会话");
      otherDraft.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
    });
    assert.equal(button("发送消息", other).disabled, false);
    directoryOffline = true;
    await click(button("立即核对"));
    assert.equal([...doc.querySelectorAll<HTMLButtonElement>("button")].some((b) => b.textContent === "已核对，解除锁定" && !b.disabled), false);
    directoryOffline = false;
    await click(button("立即核对"));
    await click(button("已核对，解除锁定"));
    assert.equal(writes.length, 1, "manual release never replays the original operation");
    await keys(button(nested.title), "F10", true);
    await click(button("删除会话", menu()));
    await click(button("删除", required(doc.querySelector("dialog"))));
    assert.equal(writes.length, 2);
    committed = true;
    await click(button("刷新会话目录"));
    assert.equal(button("新建项目").disabled, false);
    assert.doesNotMatch(tree.textContent ?? "", /子项目会话/u);
    assert.ok(receiptReads.some((item) => "session" in item && item.session === writes[0]));
    assert.ok(receiptReads.some((item) => "session" in item && item.session === writes[1]));
    assert.equal(writes.length, 2);
    await keys(button(sibling.title), "F10", true);
    await click(button("删除会话", menu()));
    deleteRefusal = "llm.interactive.session_busy";
    await click(button("删除", required(doc.querySelector("dialog"))));
    assert.equal(button("新建项目").disabled, false);
    assert.doesNotMatch(doc.body.textContent ?? "", /立即核对/u);
    deleteRefusal = null;
    await click(button("删除", required(doc.querySelector("dialog"))));
    missingSibling = true;
    await click(button("立即核对"));
    assert.doesNotMatch(tree.textContent ?? "", /父项目会话/u);
    assert.doesNotMatch(doc.body.textContent ?? "", /立即核对/u);
    assert.equal(writes.length, 4, "confirmed absence clears the target without a receipt or another write");
    committed = false;
    nestedListed = true;
    missingSibling = false;
    turnReceiptAvailable = false;
    hostApprovalAvailable = false;
    await click(button("刷新会话目录"));
    await click(button(nested.title));
    await act(async () => {
      required(Object.getOwnPropertyDescriptor(dom.window.HTMLTextAreaElement.prototype, "value")?.set).call(draft(), "保留草稿");
      draft().dispatchEvent(new dom.window.Event("input", { bubbles: true }));
    });
    assert.equal(button("发送消息", conversation()).disabled, false);
    await keys(button(child.title), "F10", true);
    await click(button("删除项目", menu()));
    await click(button("删除", required(doc.querySelector("dialog"))));
    await click(button(nested.title));
    assert.equal(button("发送消息", conversation()).disabled, true);
    await keys(button(sibling.title), "F10", true);
    assert.equal(button("重命名会话", menu()).disabled, false);
    await keys(button("重命名会话", menu()), "Escape");
    await click(button("立即核对"));
    await click(button("已核对，解除锁定"));
    assert.equal(projectWrites.length, 1);
    assert.equal(draft().value, "保留草稿");
    assert.equal(button("发送消息", conversation()).disabled, false);
  } finally {
    await act(async () => react.unmount());
    dom.window.close();
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
  }
});
