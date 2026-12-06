import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { test } from "node:test";
import { act } from "react";
import { InteractiveConversationProvider, InteractiveWorkbenchActivity, InteractiveWorkbenchSidebar } from "../src/modules/conversation/interactive-workbench.js";
import { interactiveConversationRuntime, interactiveSidebarTarget, type InteractiveConversationRuntime,
  type InteractiveProject, type InteractiveSession, type InteractiveSessionSidebar, type InteractiveSidebarStatus } from "../src/platform/interactive-conversation-runtime.js";
import { workbenchPresentationStorage } from "../src/platform/workbench-presentation-storage.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";

const id = (value: number) => value.toString(16).padStart(32, "0");
const ownerA = "a".repeat(64);
const ownerB = "b".repeat(64);
const project = (value: number, title: string, parent: number | null = null): InteractiveProject => ({
  project_id: id(value), title, revision: 1, created_at_unix_ms: 1, updated_at_unix_ms: 1, has_directory: true,
  parent_project_id: parent === null ? null : id(parent),
  capabilities: { create_project: parent === null, create_session: true, rename: true, delete: true },
});
const session = (value: number, title: string, scope: number, workspace = "workspace", logical = false): InteractiveSession => ({
  project_id: id(scope), logical_project: logical, owner_epoch: 1, permission_mode: "user_approval",
  session: { authority: "workbench", source_workspace_id: workspace, conversation_id: id(value) }, target: { kind: "workbench" },
  title, state: "open", revision: 1, created_at_unix_ms: 1, updated_at_unix_ms: 1,
  capabilities: { send: true, rename: true, close: true },
});
const activity = (row: InteractiveSession, status: InteractiveSidebarStatus = "running") => ({
  ...interactiveSidebarTarget(row), session: row, status,
});

function required<T>(value: T | null | undefined): T {
  assert.ok(value !== null && value !== undefined);
  return value;
}

async function withSidebar(run: (context: {
  document: Document;
  button: (label: string, root?: ParentNode) => HTMLButtonElement;
  click: (label: string, root?: ParentNode) => PromiseLike<void>;
  contextMenu: (button: HTMLButtonElement) => PromiseLike<void>;
  render: (runtime: InteractiveConversationRuntime, owner?: string | null, workspace?: string, active?: boolean, background?: boolean) => PromiseLike<void>;
  cold: () => Promise<void>;
  advance: (delay?: number) => PromiseLike<void>;
  pending: () => number;
}) => Promise<void>) {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://validation.invalid/", pretendToBeVisual: true });
  const window = dom.window as Window;
  const document = window.document;
  const globals = { window, document, localStorage: window.localStorage, IS_REACT_ACT_ENVIRONMENT: true };
  const previous = Object.keys(globals).map((name) => [name, Object.getOwnPropertyDescriptor(globalThis, name)] as const);
  for (const [name, value] of Object.entries(globals)) Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  const { createRoot } = await import("react-dom/client");
  const node = required(document.getElementById("root"));
  let react = createRoot(node);
  const button = (label: string, root: ParentNode = document) => required([...root.querySelectorAll<HTMLButtonElement>("button")]
    .find((item) => (item.getAttribute("aria-label") ?? item.textContent?.trim()) === label && item.closest("[hidden]") === null));
  const scheduled = new Map<number, { handler: () => void; delay: number }>();
  const setTimeout = window.setTimeout.bind(window);
  const clearTimeout = window.clearTimeout.bind(window);
  let nextTimer = 0;
  window.setTimeout = (handler, delay, ...args) => {
    if ((delay !== 1_500 && delay !== 3_000) || typeof handler !== "function") return setTimeout(handler, delay, ...args);
    const key = --nextTimer;
    scheduled.set(key, { delay, handler: () => handler(...args) });
    return key;
  };
  window.clearTimeout = (timer) => { if (timer !== undefined && timer < 0) scheduled.delete(timer); else clearTimeout(timer); };
  try {
    await run({
      document, button,
      click: (label, root) => act(async () => button(label, root).click()),
      contextMenu: (anchor) => act(async () => { anchor.dispatchEvent(new dom.window.MouseEvent("contextmenu", { bubbles: true, cancelable: true })); }),
      render: (runtime, owner = ownerA, workspace = "workspace", active = true, background = false) => act(async () =>
        react.render(<InteractiveConversationProvider active={active} backgroundActivityAvailable={background} runtime={runtime} presentationOwnerId={owner} workspaceId={workspace}>
          <InteractiveWorkbenchActivity />{active && <InteractiveWorkbenchSidebar />}
        </InteractiveConversationProvider>)),
      cold: async () => {
        await act(async () => react.unmount());
        react = createRoot(node);
      },
      advance: (delay = 1_500) => act(async () => {
        assert.equal(scheduled.size, 1, "only one workspace activity poll is scheduled");
        const [key, timer] = required(scheduled.entries().next().value);
        assert.equal(timer.delay, delay);
        scheduled.delete(key);
        timer.handler();
      }),
      pending: () => scheduled.size,
    });
  } finally {
    await act(async () => react.unmount());
    dom.window.close();
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
  }
}

test("cold directory waits for a fresh successful sidebar read and retries at most once", async () => {
  await withSidebar(async ({ document, button, render, advance }) => {
    const row = project(1, "Recovered project");
    const chat = session(11, "Recovered conversation", 1);
    let projects = 0;
    let sessions = 0;
    let fail = true;
    let delay = true;
    let release: () => void = () => assert.fail("no pending sidebar read");
    const runtime: InteractiveConversationRuntime = {
      ...interactiveConversationRuntime,
      listProjects: async () => {
        projects++;
        if (fail) throw new DesktopRuntimeError("llm.workbench.not_ready", "");
        return { projects: [row], nextCursor: null };
      },
      listSessions: async () => { sessions++; return { sessions: [chat], nextCursor: null }; },
      readSessionSidebar: async (_workspace, _pins, known) => {
        if (delay) await new Promise<void>((resolve) => { release = resolve; });
        return { catalogGeneration: 7, pinned: known === 7 ? null : [], activity: [], projects: [] };
      },
    };
    await render(runtime);
    assert.match(document.querySelector('[role="alert"]')?.textContent ?? "", /llm\.workbench\.not_ready/u);
    assert.equal(projects, 1);
    delay = false;
    fail = false;
    await act(async () => release());
    assert.equal(projects, 1, "a sidebar read started before the failure is not a recovery signal");
    await advance();
    assert.equal(projects, 2);
    assert.equal(sessions, 2);
    assert.ok(button(chat.title));
    await advance();
    assert.equal(projects, 2);

    fail = true;
    await render(runtime, ownerB);
    assert.equal(projects, 3);
    await advance();
    assert.equal(projects, 4, "a newly scoped initial failure gets one recovery opportunity");
    await advance();
    assert.equal(projects, 4, "a failed recovery does not rearm even with further healthy sidebar reads");
    assert.match(document.querySelector('[role="alert"]')?.textContent ?? "", /llm\.workbench\.not_ready/u);
    await render(runtime, ownerB, "workspace", false, true);
    await advance();
    assert.equal(projects, 4, "background polling does not reopen the directory");
  });
});

test("all execution activities render independently, including a scheduled row beyond loaded pages", async () => {
  await withSidebar(async ({ document, button, click, render, advance, pending }) => {
    const ordinary = project(1, "Ordinary");
    const parent = project(2, "Scheduled project");
    const child = project(3, "Scheduled child", 2);
    const rows = [11, 12, 13, 14].map((value) => session(value, `Parallel ${value}`, 1));
    const scheduled = session(21, "Scheduled run", 3);
    const secondPage = session(31, "Second page", 1);
    const requests: (string | null)[] = [];
    const generations: (number | undefined)[] = [];
    let eventReads = 0;
    let fail = false;
    let current: InteractiveSessionSidebar = {
      catalogGeneration: 7, pinned: [], activity: rows.map((row) => activity(row)), projects: [ordinary],
    };
    const runtime: InteractiveConversationRuntime = {
      ...interactiveConversationRuntime,
      listProjects: async () => ({ projects: [ordinary], nextCursor: null }),
      listSessions: async (cursor = null) => {
        requests.push(cursor);
        return cursor === null ? { sessions: rows, nextCursor: "p2" } : { sessions: [secondPage], nextCursor: "p3" };
      },
      readEvents: async () => { eventReads++; throw new Error("sidebar must never read a transcript"); },
      readSessionSidebar: async (workspace, pins, generation) => {
        assert.equal(workspace, "workspace");
        assert.deepEqual(pins, []);
        generations.push(generation);
        if (fail) throw new Error("owner read unavailable");
        return current;
      },
    };
    const spinnerCount = () => document.querySelectorAll('[data-session-activity="running"] .spin').length;
    await render(runtime);
    assert.equal(spinnerCount(), 4);
    await click("更多会话");
    assert.ok(button(secondPage.title));
    current = { catalogGeneration: 8, pinned: [], activity: [...current.activity, activity(scheduled)], projects: [ordinary, parent, child] };
    await advance();
    assert.equal(spinnerCount(), 5);
    assert.equal(button(scheduled.title).closest("ul")?.getAttribute("aria-label"), child.title);
    assert.equal(button(child.title).closest("ul")?.getAttribute("aria-label"), parent.title);
    assert.ok(button(secondPage.title));
    assert.deepEqual(requests, [null, "p2", null, "p2"], "catalog changes refresh the exact loaded pages");
    await click(ordinary.title);
    assert.equal(button(ordinary.title).getAttribute("aria-expanded"), "false");
    assert.equal(button(ordinary.title).querySelector("[data-activity-summary]")?.getAttribute("aria-label"), "运行中：4 个会话");
    current = { ...current, catalogGeneration: 9, activity: current.activity.slice(1) };
    await advance();
    assert.equal(button(ordinary.title).getAttribute("aria-expanded"), "false", "activity refresh preserves expanded/collapsed folders");
    await click(ordinary.title);
    assert.equal(button(rows[0]!.title).querySelector("[data-session-activity]"), null);
    assert.equal(spinnerCount(), 4, "a completion removes only the matching spinner");
    current = { ...current, activity: [activity(rows[1]!, "queued"), activity(rows[2]!, "waiting_approval"), ...current.activity.slice(2)] };
    await advance();
    assert.equal(spinnerCount(), 2);
    assert.equal(button(rows[1]!.title).querySelector('[data-session-activity="queued"] .spin'), null);
    assert.equal(button(rows[2]!.title).querySelector('[data-session-activity="waiting_approval"] .spin'), null);
    fail = true;
    await advance();
    assert.equal(spinnerCount(), 0);
    assert.equal(document.querySelectorAll('[data-session-activity="unconfirmed"]').length, 4);
    fail = false;
    await advance(3_000);
    assert.equal(spinnerCount(), 2, "a confirmed poll restores only genuinely running badges");
    assert.deepEqual(generations, [undefined, 7, 8, 9, 9, undefined]);
    assert.equal(eventReads, 0);
    await render(runtime, ownerA, "workspace", false);
    assert.equal(pending(), 0);
  });
});

test("closed workbench observes newly started activity without directory or event reads and drops a late owner response", async () => {
  await withSidebar(async ({ document, render, advance, pending, cold }) => {
    const scheduled = session(21, "Scheduled run", 3);
    let rows: InteractiveSessionSidebar["activity"] = [];
    let delayed = false;
    let release: () => void = () => assert.fail("no read to release");
    let reads = 0;
    let hiddenReads = 0;
    const runtime: InteractiveConversationRuntime = { ...interactiveConversationRuntime,
      listProjects: async () => { hiddenReads++; throw new Error("hidden directory read"); },
      listSessions: async () => { hiddenReads++; throw new Error("hidden directory read"); },
      readEvents: async () => { hiddenReads++; throw new Error("hidden transcript read"); },
      readSessionSidebar: async () => {
        reads++;
        if (delayed) await new Promise<void>((resolve) => { release = resolve; });
        return { catalogGeneration: 1, pinned: [], activity: rows, projects: [] };
      },
    };
    const badge = () => document.querySelector("[data-activity-summary]")?.getAttribute("aria-label");
    await render(runtime, ownerA, "workspace", false, true);
    assert.equal(badge(), undefined);
    rows = [activity(scheduled), activity(session(31, "Another", 2), "queued")];
    await advance();
    assert.equal(badge(), "运行中：1 个会话，排队中：1 个会话");
    delayed = true;
    await advance();
    const before = reads;
    await render(runtime, null, "remote", false, false);
    assert.equal(badge(), undefined);
    await act(async () => release());
    assert.equal(pending(), 0);
    assert.equal(reads, before);
    assert.equal(badge(), undefined);
    delayed = false;
    rows = [];
    await render(runtime, ownerB, "workspace", false, true);
    assert.equal(badge(), undefined);
    assert.equal(pending(), 1);
    await cold();
    assert.equal(pending(), 0);
    assert.equal(hiddenReads, 0);
  });
});

test("right-click pins duplicate an exact session without moving its project, survive cold open, and stay scoped", async () => {
  await withSidebar(async ({ document, button, click, contextMenu, render, cold }) => {
    const top = project(1, "Project");
    const child = project(2, "Child", 1);
    const duplicate = session(11, "Same session name", 1);
    const chosen = session(12, "Same session name", 2);
    const otherWorkspace = { ...chosen, session: { ...chosen.session, source_workspace_id: "other" } };
    let omitted = false;
    const runtime = (workspace: string): InteractiveConversationRuntime => ({
      ...interactiveConversationRuntime,
      listProjects: async () => ({ projects: [top, child], nextCursor: null }),
      listSessions: async () => ({ sessions: workspace === "workspace" ? omitted ? [duplicate] : [duplicate, chosen] : [otherWorkspace], nextCursor: null }),
      readSessionSidebar: async (requested, pins) => {
        assert.equal(requested, workspace);
        return { catalogGeneration: 7, activity: [], projects: [], pinned: workspace === "workspace" &&
          pins.some((pin) => pin.conversation_id === chosen.session.conversation_id && pin.project_id === child.project_id && pin.owner_epoch === 1) ? [chosen] : [] };
      },
    });
    const main = runtime("workspace");
    const other = runtime("other");
    const presentation = { hostWindow: { width: 1200, height: 900 }, inspector: { open: true, width: 330 } };
    assert.ok(workbenchPresentationStorage.save(ownerA, presentation));
    const pinned = () => document.querySelector('ul[aria-label="置顶会话"]');
    const regular = () => required(document.querySelector('ul[aria-label="项目与会话"]'));
    const childList = () => required(document.querySelector(`ul[aria-label="${child.title}"]`));
    const menu = () => required(document.querySelector('[role="menu"]'));
    const titles = () => [...regular().querySelectorAll(`button[aria-label="${chosen.title}"]`)];
    await render(main);
    const initial = titles();
    assert.equal(initial.length, 2);
    assert.equal(pinned(), null);
    await contextMenu(button(chosen.title, childList()));
    await click("置顶会话", menu());
    assert.equal(button(chosen.title, required(pinned())).closest("ul"), pinned());
    assert.ok(required(pinned()).compareDocumentPosition(regular()) & 4, "the extra entry is above the original directory");
    assert.deepEqual(titles(), initial, "both original rows stay in their own projects");
    assert.deepEqual(workbenchPresentationStorage.loadSessionPins(ownerA, "workspace"), [interactiveSidebarTarget(chosen)]);

    await render(main, ownerB);
    assert.equal(pinned(), null, "another identity cannot inherit the pin");
    await render(other, ownerA, "other");
    assert.equal(pinned(), null, "another workspace cannot inherit even an identical reference");
    await cold();
    omitted = true;
    await render(main);
    assert.ok(button(chosen.title, required(pinned())), "cold open resolves pins beyond the first directory page");
    assert.equal(titles().length, 1, "the targeted read does not promote an idle pin into the ordinary list");
    await contextMenu(button(chosen.title, required(pinned())));
    await click("取消置顶", menu());
    assert.equal(pinned(), null);
    assert.deepEqual(workbenchPresentationStorage.loadSessionPins(ownerA, "workspace"), []);
    assert.deepEqual(workbenchPresentationStorage.load(ownerA), presentation, "writing pins preserves window and inspector preferences");
  });
});
