import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import type { LocalFileEntryView, LocalFileShortcutSaveRequest, LocalFileShortcutView, LocalFileViewLease,
  WorkspacePageDeclaration } from "../../../.tmp/yichen-contracts/index.js";
import type { LocalFilesBrowsePort } from "../src/platform/local-files-runtime.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import { LocalFilesWindowSessions, LocalFilesWindowSessionScopes, localFilesShortcutErrorText } from "../src/modules/local-files/local-files-window-sessions.js";
import { LocalFilesSidebar } from "../src/modules/local-files/local-files-sidebar.js";
import { LocalFilesView } from "../src/modules/local-files/local-files-view.js";

const directory: LocalFileEntryView = { entry_ref: "directory", display_name: "Documents", revision: "revision", kind: "directory",
  byte_length: null, allowed_actions: ["list"] };
const child = { ...directory, entry_ref: "child", display_name: "Child" };
const root = { key: "root", displayName: "Disk", selector: "opaque-root", availability: "available" };
const workspace: WorkspacePageDeclaration = { schema_version: 1, workspace_id: "local", display_name: "Personal",
  kind: "local_personal", fixed_modules: [], components: [], missing_components: [] };

function fixture(overrides: Partial<LocalFilesBrowsePort> = {}) {
  const calls: Array<Readonly<{ kind: string; argument?: unknown }>> = [];
  let nextView = 0;
  const factory = (): LocalFilesBrowsePort => ({
    source: "native_owner", open: async windowKey => { calls.push({ kind: "open", argument: windowKey });
      return { view_ref: `view-${++nextView}`, page_generation: 1 }; },
    replace: async view => ({ ...view, page_generation: view.page_generation + 1 }),
    close: async view => { calls.push({ kind: "close-view", argument: view }); },
    closeWindow: async key => { calls.push({ kind: "close-window", argument: key }); },
    home: async view => { calls.push({ kind: "home", argument: view }); return { ...view, page_generation: view.page_generation + 1 }; },
    roots: async () => { calls.push({ kind: "roots" }); return { roots: [root], after: null }; },
    enter: async () => directory,
    list: async (_view, request) => { calls.push({ kind: "list", argument: request }); return { directory_ref: request.directory_ref,
      revision: "page", entries: [child], next_cursor: null }; },
    navigate: async view => ({ view: { ...view, page_generation: view.page_generation + 1 }, directory: child }),
    parent: async view => ({ view: { ...view, page_generation: view.page_generation + 1 }, directory }),
    refresh: async view => ({ view: { ...view, page_generation: view.page_generation + 1 }, directory }),
    ...overrides,
  });
  return { sessions: new LocalFilesWindowSessions(factory), calls };
}

test("one window retains its controller, directory, selection and scroll across projections; explicit close frees its family", async () => {
  const { sessions, calls } = fixture();
  const session = sessions.session("window-1");
  await session.start();
  await session.controller.enter(root);
  session.controller.select(child.entry_ref);
  session.controller.setScrollTop(720);
  sessions.reconcile(["window-1"]);
  const fullscreen = sessions.session("window-1");
  await fullscreen.start();
  assert.equal(fullscreen, session);
  assert.equal(fullscreen.controller.snapshot().directory?.entry_ref, directory.entry_ref);
  assert.equal(fullscreen.controller.snapshot().selectedRef, child.entry_ref);
  assert.equal(fullscreen.controller.snapshot().scrollTop, 720);
  assert.equal(calls.filter(call => call.kind === "open").length, 1);
  assert.equal(calls.filter(call => call.kind === "home").length, 0);
  sessions.reconcile([]);
  assert.equal(sessions.find("window-1"), undefined);
  assert.deepEqual(calls.filter(call => call.kind === "close-window"), [{ kind: "close-window", argument: "window-1" }]);
  assert.equal(calls.filter(call => call.kind === "close-view").length, 1);
  assert.equal(calls.some(call => call.kind.includes("transfer")), false);
});

test("normal render reconciliation and effect replay retain windows, but a scope owner disconnect disposes them", async () => {
  const one = fixture();
  const two = fixture();
  const session = one.sessions.session("same-window-id");
  await session.start();
  const disconnect = one.sessions.connect();
  disconnect();
  const realDisconnect = one.sessions.connect();
  await Promise.resolve();
  one.sessions.reconcile(["same-window-id"]);
  assert.equal(one.sessions.session("same-window-id"), session);
  assert.equal(one.calls.some(call => call.kind === "close-window"), false);
  assert.notEqual(two.sessions.session("same-window-id"), session);
  realDisconnect();
  await Promise.resolve();
  assert.equal(one.calls.filter(call => call.kind === "close-window").length, 1);
  assert.equal(two.calls.length, 0);
  two.sessions.dispose();
});

test("identity scope replacement releases old view references without sending an old window key to the new identity", async () => {
  const { sessions, calls } = fixture();
  await sessions.session("reused-layout-window").start();
  const disconnect = sessions.connect(() => false);
  disconnect();
  await Promise.resolve();
  assert.equal(sessions.find("reused-layout-window"), undefined);
  assert.equal(calls.filter(call => call.kind === "close-view").length, 1);
  assert.equal(calls.filter(call => call.kind === "close-window").length, 0);
});

test("same identity can switch workspace sources and return without restarting or releasing existing file windows", async () => {
  const scopes = new LocalFilesWindowSessionScopes();
  const local = fixture();
  const remote = fixture({ source: "remote" });
  const sessions = scopes.scope("local-source", () => local.sessions);
  const session = sessions.session("retained-window");
  await session.start();
  await session.controller.enter(root);
  session.controller.select(child.entry_ref);
  session.controller.setScrollTop(900);
  scopes.scope("remote-source", () => remote.sessions).reconcile([]);
  const disconnect = scopes.connect();
  disconnect();
  const identityDisconnect = scopes.connect();
  await Promise.resolve();
  const returned = scopes.scope("local-source", () => assert.fail("source must already exist"));
  returned.reconcile(["retained-window"]);
  assert.equal(returned.session("retained-window"), session);
  await session.start();
  assert.equal(session.controller.snapshot().directory?.entry_ref, directory.entry_ref);
  assert.equal(session.controller.snapshot().selectedRef, child.entry_ref);
  assert.equal(session.controller.snapshot().scrollTop, 900);
  assert.equal(local.calls.filter(call => call.kind === "open").length, 1);
  assert.equal(local.calls.filter(call => call.kind === "home").length, 0);
  assert.equal(local.calls.some(call => call.kind.includes("close")), false);
  identityDisconnect();
  await Promise.resolve();
  assert.equal(local.calls.filter(call => call.kind === "close-view").length, 1);
  assert.equal(local.calls.filter(call => call.kind === "close-window").length, 0);
});

test("explicit close waits for acknowledgement, preserves a failed window for retry, and releases accepted display state once", async () => {
  let attempts = 0;
  let acknowledge!: () => void;
  const acknowledgement = new Promise<void>(resolve => { acknowledge = resolve; });
  const { sessions, calls } = fixture({ closeWindow: async () => {
    attempts += 1;
    if (attempts === 1) throw new DesktopRuntimeError("local_files.unavailable", "test");
    await acknowledgement;
  } });
  const session = sessions.session("retry-window");
  await session.start();
  await session.controller.enter(root);
  session.controller.select(child.entry_ref);
  session.controller.setScrollTop(360);
  await assert.rejects(sessions.closeWindow("retry-window"), { code: "local_files.unavailable" });
  assert.equal(sessions.find("retry-window"), session);
  assert.equal(sessions.closeState("retry-window")?.closing, false);
  assert.equal(session.controller.snapshot().selectedRef, child.entry_ref);
  assert.equal(session.controller.snapshot().scrollTop, 360);
  assert.equal(calls.some(call => call.kind === "close-view"), false);
  const closing = sessions.closeWindow("retry-window");
  assert.equal(sessions.closeWindow("retry-window"), closing);
  await Promise.resolve();
  assert.equal(sessions.closeState("retry-window")?.closing, true);
  assert.equal(sessions.find("retry-window"), session);
  acknowledge();
  await closing;
  assert.equal(sessions.find("retry-window"), undefined);
  assert.equal(calls.filter(call => call.kind === "close-view").length, 1);
  assert.equal(attempts, 2);
});

test("durably accepted remote pending close removes only display state; rejected acceptance retains the same window", async () => {
  let acknowledgement = { closed: false, pending: false };
  const { sessions, calls } = fixture({ source: "remote", closeWindow: async () => acknowledgement });
  const session = sessions.session("offline-window");
  await session.start();
  await session.controller.enter(root);
  session.controller.select(child.entry_ref);
  await assert.rejects(sessions.closeWindow("offline-window"), { code: "remote.response_binding_invalid" });
  assert.equal(sessions.find("offline-window"), session);
  assert.equal(session.controller.snapshot().selectedRef, child.entry_ref);
  assert.equal(calls.some(call => call.kind === "close-view"), false);
  acknowledgement = { closed: false, pending: true };
  assert.deepEqual(await sessions.closeWindow("offline-window"), acknowledgement);
  assert.equal(sessions.find("offline-window"), undefined);
  assert.equal(calls.filter(call => call.kind === "close-view").length, 1);
  assert.equal(calls.some(call => call.kind.includes("transfer")), false);
});

test("shortcut listing reads metadata only, manual saves bind current capabilities, and five shortcuts block a sixth", async () => {
  let saved: Readonly<{ view: LocalFileViewLease; request: LocalFileShortcutSaveRequest }> | null = null;
  let metadata: LocalFileShortcutView[] = Array.from({ length: 5 }, (_, index) => ({ shortcut_id: `${index}`, display_name: `Saved ${index}` }));
  const { sessions, calls } = fixture({ shortcuts: async () => metadata,
    saveShortcut: async (view, request) => { saved = { view, request }; const value = { shortcut_id: "new", display_name: request.display_name };
      metadata = [...metadata, value]; return value; },
    deleteShortcut: async request => { metadata = metadata.filter(value => value.shortcut_id !== request.shortcut_id); },
  });
  await sessions.loadShortcuts();
  assert.equal(calls.length, 0);
  const session = sessions.session("manual-window");
  await session.start();
  await session.controller.enter(root);
  await sessions.saveShortcut("manual-window", "original-operation", "Documents");
  assert.equal(saved, null);
  assert.match(localFilesShortcutErrorText(sessions.shortcutSnapshot().error), /5/);
  await sessions.deleteShortcut("0", "delete-operation");
  await sessions.saveShortcut("manual-window", "save-operation", "Documents");
  assert.deepEqual(saved, { view: { view_ref: "view-1", page_generation: 1 }, request: {
    operation_id: "save-operation", directory_ref: directory.entry_ref, expected_revision: directory.revision, display_name: "Documents",
  } });
  assert.equal(sessions.shortcutSnapshot().shortcuts.length, 5);
  assert.equal(calls.filter(call => call.kind === "list").length, 1);
  sessions.dispose();
});

test("only a clicked shortcut opens a new window; invalid or revoked locations never read a directory", async () => {
  const failure = new DesktopRuntimeError("local_files.browse_location_changed", "test");
  const { sessions, calls } = fixture({ shortcuts: async () => [{ shortcut_id: "saved-id", display_name: "Saved" }],
    openShortcut: async (_view, shortcutId) => { assert.equal(shortcutId, "saved-id"); throw failure; },
  });
  await sessions.loadShortcuts();
  assert.equal(calls.length, 0);
  sessions.prepareShortcut("clicked-window", "saved-id");
  await sessions.session("clicked-window").start();
  const state = sessions.find("clicked-window")!.controller.snapshot();
  assert.equal(state.error, failure);
  assert.equal(state.page, null);
  assert.equal(calls.filter(call => call.kind === "list").length, 0);
  assert.match(localFilesShortcutErrorText(state.error), /失效/);
  sessions.dispose();
});

test("an uncertain original shortcut remains queryable at the five-item quota without another save effect", async () => {
  let metadata = Array.from({ length: 4 }, (_, index) => ({ shortcut_id: String(index), display_name: `Saved ${index}` }));
  let effects = 0;
  let lookups = 0;
  const { sessions } = fixture({ shortcuts: async () => metadata,
    saveShortcut: async () => {
      effects += 1;
      metadata = [...metadata, { shortcut_id: "uncertain", display_name: "Documents" }];
      throw new DesktopRuntimeError("local_files.intake_uncertain", "test");
    },
    lookupShortcut: async () => { lookups += 1; return { shortcut_id: "uncertain", display_name: "Documents" }; },
  });
  const session = sessions.session("unknown-window");
  await session.start();
  await session.controller.enter(root);
  await sessions.loadShortcuts();
  await sessions.saveShortcut("unknown-window", "original-key", "Documents");
  await sessions.loadShortcuts();
  assert.equal(sessions.shortcutSnapshot().shortcuts.length, 5);
  const pending = renderToStaticMarkup(<LocalFilesView workspace={workspace} personId="shortcut-person" runtimeScope="shortcut-quota"
    windowSession={session} windowSessions={sessions} />);
  assert.match(pending, /aria-label="查询原快捷路径"/);
  assert.match(pending, /原操作编号：<code>original-key<\/code>/);
  await sessions.saveShortcut("unknown-window", "original-key", "Documents");
  assert.equal(lookups, 1);
  assert.equal(effects, 1);
  assert.equal(session.controller.pendingShortcut(), null);
  await sessions.saveShortcut("unknown-window", "new-key", "Documents");
  assert.equal(effects, 1, "new saves still obey the existing quota");
  assert.match(localFilesShortcutErrorText(sessions.shortcutSnapshot().error), /5/);
  sessions.dispose();
});

test("sidebar has one New Window command, focusable window rows and manual quick navigation, not a second page or transfer entry", () => {
  const { sessions } = fixture();
  const html = renderToStaticMarkup(<LocalFilesSidebar workspace={workspace} personId="person" sessions={sessions}
    windows={[{ id: "window-1", title: "File", desktopLabel: "Main", active: true }]}
    onOpenWindow={() => {}} onFocusWindow={() => {}} onOpenShortcut={() => {}} />);
  assert.equal((html.match(/新窗口/g) ?? []).length, 1);
  assert.match(html, /aria-label="聚焦文件窗口 1/);
  assert.match(html, /aria-pressed="true"/);
  assert.match(html, /快速导航/);
  assert.doesNotMatch(html, /完整页面|新文件窗口|下载中心|上传与下载/);
  const full = renderToStaticMarkup(<LocalFilesSidebar workspace={workspace} personId="person" sessions={sessions}
    windows={Array.from({ length: 5 }, (_, index) => ({ id: `${index}`, title: "File", desktopLabel: "Main", active: false }))}
    onOpenWindow={() => assert.fail("no replacement")} onFocusWindow={() => {}} onOpenShortcut={() => {}} />);
  assert.match(full, /disabled=""[^>]*>.*?新窗口/);
  assert.match(full, /请先关闭一个/);
  sessions.dispose();
});

test("file toolbar expands the same window session and preserves projected browse selection", async () => {
  const { sessions, calls } = fixture();
  const session = sessions.session("toolbar-window");
  await session.start();
  await session.controller.enter(root);
  session.controller.select(child.entry_ref);
  const window = renderToStaticMarkup(<LocalFilesView workspace={workspace} personId="person" runtimeScope="scope"
    windowSession={session} windowSessions={sessions} onExpand={() => {}} />);
  const fullscreen = renderToStaticMarkup(<LocalFilesView workspace={workspace} personId="person" runtimeScope="scope"
    windowSession={sessions.session("toolbar-window")} windowSessions={sessions} />);
  assert.match(window, /aria-label="放大为全窗口页面"/);
  assert.match(window, /aria-label="保存当前目录为快捷路径"/);
  assert.doesNotMatch(fullscreen, /aria-label="放大为全窗口页面"/);
  assert.match(fullscreen, /aria-selected="true"/);
  assert.match(fullscreen, /Documents/);
  assert.equal(calls.filter(call => call.kind === "open").length, 1);
  sessions.dispose();
});

test("file navigation does not project an owner session into a shared or unauthenticated view", async () => {
  const { sessions, calls } = fixture();
  const session = sessions.session("native-session");
  await session.start();
  await session.controller.enter(root);
  const remote: WorkspacePageDeclaration = { ...workspace, workspace_id: "another-source", kind: "server", fixed_modules: [{
    module_id: "server.local_files", kind: "local_files", service_mode: "workspace_service", availability: "available", display_name: "Files",
  }] };
  const before = calls.length;
  for (const [source, person] of [[remote, "person"], [workspace, null]] as const) {
    const markup = renderToStaticMarkup(<LocalFilesView workspace={source} personId={person} runtimeScope="different-scope"
      windowSession={session} windowSessions={sessions} />);
    assert.doesNotMatch(markup, /Disk|Documents|目录导航/);
    assert.match(markup, /未开放文件浏览|完成本机身份认证/);
  }
  assert.equal(calls.length, before);
  sessions.dispose();
});

test("sidebar New Window retains local five, remote three, unavailable source and missing identity guards", () => {
  const remote = { ...workspace, kind: "server" as const, fixed_modules: [{ module_id: "server.local_files", kind: "local_files" as const,
    service_mode: "workspace_service" as const, availability: "available" as const, display_name: "Files" }] };
  const windows = (count: number) => Array.from({ length: count }, (_, index) => ({ id: String(index), title: "File",
    desktopLabel: "Main", active: false }));
  const render = (source: WorkspacePageDeclaration, count: number, personId: string | null = "person") =>
    renderToStaticMarkup(<LocalFilesSidebar workspace={source} personId={personId} sessions={null} windows={windows(count)}
      onOpenWindow={() => assert.fail("render must not create windows")} onFocusWindow={() => {}} onOpenShortcut={() => {}} />);
  assert.doesNotMatch(render(workspace, 4), /disabled=""[^>]*>.*?新窗口/);
  assert.match(render(workspace, 5), /disabled=""[^>]*>.*?新窗口/);
  assert.doesNotMatch(render(remote, 2), /disabled=""[^>]*>.*?新窗口/);
  assert.match(render(remote, 3), /disabled=""[^>]*>.*?新窗口/);
  assert.match(render({ ...remote, fixed_modules: [] }, 0), /disabled=""[^>]*>.*?新窗口/);
  assert.match(render(workspace, 0, null), /disabled=""[^>]*>.*?新窗口/);
});
