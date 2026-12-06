import assert from "node:assert/strict";
import { test, type TestContext } from "node:test";
import { createRequire } from "node:module";
import { act } from "react";
import { ConversationLocalFiles } from "../src/modules/conversation/conversation-local-files.js";
import { createNativeLocalFilesRuntime, type LocalFilesBrowsePort } from "../src/platform/local-files-runtime.js";
import type { LocalFileEntryView, LocalFileViewDirectory } from "../../../.tmp/yichen-contracts/index.js";

async function mount(t: TestContext) {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://validation.invalid/" });
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({ window: dom.window, document: dom.window.document,
    navigator: dom.window.navigator, HTMLElement: dom.window.HTMLElement, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  }
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(dom.window.document.getElementById("root")!);
  t.after(async () => {
    await act(async () => { root.unmount(); });
    dom.window.close();
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
  });
  return { root, doc: dom.window.document };
}

test("conversation files reuse browse leases, bound rows, and close display without granting attachments", { timeout: 10_000 }, async (t) => {
  const { root, doc } = await mount(t);
  const directory = { entry_ref: "root", display_name: "Project", kind: "directory" as const, revision: "r1",
    byte_length: null, allowed_actions: ["list" as const] };
  let closes = 0, roots = 0, lists = 0;
  let finish!: () => void;
  const listed = new Promise<void>(resolve => { finish = resolve; });
  const port: LocalFilesBrowsePort = {
    source: "native_owner", open: async () => ({ view_ref: "view", page_generation: 1 }),
    replace: async view => ({ ...view, page_generation: view.page_generation + 1 }), close: async () => { closes += 1; },
    roots: async () => { roots += 1; return { roots: [{ key: "drive", displayName: "Disk", availability: "available", selector: "opaque" }], after: null }; },
    enter: async () => directory,
    list: async (_view, request) => {
      lists += 1;
      const offset = Number(request.cursor ?? 0), end = Math.min(200, offset + request.page_size);
      if (end === 200) finish();
      return { directory_ref: request.directory_ref, revision: "r1", next_cursor: end === 200 ? null : String(end),
        entries: Array.from({ length: end - offset }, (_, index) => ({ ...directory, entry_ref: `folder-${index + offset}`, display_name: `Folder ${index + offset}` })) };
    },
    navigate: async view => ({ view: { ...view, page_generation: view.page_generation + 1 }, directory }),
    parent: async view => ({ view: { ...view, page_generation: view.page_generation + 1 }, directory }),
    refresh: async view => ({ view: { ...view, page_generation: view.page_generation + 1 }, directory }),
  };
  await act(async () => { root.render(<ConversationLocalFiles runtime={port} />); });
  assert.equal(roots, 1); assert.equal(lists, 0);
  const disk = [...doc.querySelectorAll("button")].find(button => button.textContent === "Disk")!;
  await act(async () => { disk.click(); await listed; });
  assert.equal(lists, 4);
  assert.equal(doc.querySelectorAll("li").length, 64);
  await act(async () => { (doc.querySelector('[aria-label="下一批文件"]') as HTMLButtonElement).click(); });
  assert.equal(doc.querySelectorAll("li").length, 64);
  assert.match(doc.querySelector("li")!.textContent!, /Folder 64/);
  assert.equal(lists, 4, "paging the display does not reread the directory");
  await act(async () => { root.unmount(); });
  assert.ok(closes > 0);
});

function directory(ref: string, name: string): LocalFileEntryView {
  return { entry_ref: ref, display_name: name, kind: "directory", revision: "entry-revision", byte_length: null, allowed_actions: ["list"] };
}

test("the project hint lands through paged native observations and Home stays at This PC", { timeout: 10_000 }, async (t) => {
  const { root, doc } = await mount(t);
  const views = [1, 2, 3, 4].map(page_generation => ({ view_ref: "1".repeat(64), page_generation }));
  const [first, second, third, home] = views;
  const drive = directory("2".repeat(64), "Drive");
  const projects = directory("3".repeat(64), "My Projects");
  const project = directory("4".repeat(64), "\u89C4\u5212");
  const entry: LocalFileEntryView = { ...directory("5".repeat(64), "notes.txt"), kind: "file", byte_length: 12 };
  const cursor = "6".repeat(64);
  const projectsSelector = "a1." + "7".repeat(64);
  const projectSelector = "a2." + "8".repeat(64);
  const roots = ["C", "I"].map(letter => ({
    root_id: `choice-${letter}`, label: `${letter}:\\`, kind: "logical_drive", availability: "unchecked",
  }));
  const expected = [
    { name: "local_files_view_open", args: {}, reply: first },
    { name: "local_files_roots", args: { view: first }, reply: roots },
    { name: "local_files_enter_root", args: { view: first, rootId: "choice-I" }, reply: drive },
    { name: "local_files_list", args: { view: first, request: { directory_ref: drive.entry_ref, cursor: null, page_size: 64 } },
      reply: { directory_ref: drive.entry_ref, revision: "r1", entries: [], next_cursor: cursor } },
    { name: "local_files_list", args: { view: first, request: { directory_ref: drive.entry_ref, cursor, page_size: 64 } },
      reply: { directory_ref: drive.entry_ref, revision: "r1", entries: [{ ...projects, display_selector: projectsSelector }], next_cursor: null } },
    { name: "local_files_view_navigate_display", args: { view: first, selector: projectsSelector },
      reply: { view: second, directory: projects } },
    { name: "local_files_list", args: { view: second, request: { directory_ref: projects.entry_ref, cursor: null, page_size: 64 } },
      reply: { directory_ref: projects.entry_ref, revision: "r2", entries: [{ ...project, display_selector: projectSelector }], next_cursor: null } },
    { name: "local_files_view_navigate_display", args: { view: second, selector: projectSelector },
      reply: { view: third, directory: project } },
    { name: "local_files_list", args: { view: third, request: { directory_ref: project.entry_ref, cursor: null, page_size: 64 } },
      reply: { directory_ref: project.entry_ref, revision: "r3", entries: [entry], next_cursor: null } },
    { name: "local_files_view_home", args: { view: third }, reply: home },
    { name: "local_files_roots", args: { view: home }, reply: roots },
  ];
  const calls: unknown[] = [];
  const runtime = createNativeLocalFilesRuntime(async <T,>(name: string, args: Record<string, unknown>) => {
    const reply = expected[calls.length]?.reply;
    calls.push({ name, args });
    return reply as T;
  });
  const initialProjectPath = "\\\\?\\i:\\My Projects\\" + project.display_name;
  await act(async () => { root.render(<ConversationLocalFiles runtime={runtime} initialProjectPath={initialProjectPath} />); });
  assert.equal(doc.querySelector("header strong")?.textContent, project.display_name);
  assert.equal(doc.querySelector("li")?.textContent, "notes.txt");
  await act(async () => { (doc.querySelector('[aria-label="此电脑"]') as HTMLButtonElement).click(); });
  assert.deepEqual([...doc.querySelectorAll("li")].map(row => row.textContent), ["C:\\", "I:\\"]);
  assert.deepEqual(calls, expected.map(({ name, args }) => ({ name, args })));
});

test("an old project route cannot publish rows after the project path changes", { timeout: 10_000 }, async (t) => {
  const { root, doc } = await mount(t);
  const reads: string[] = [], closed: string[] = [];
  const drive = directory("drive", "I:\\");
  const old = directory("old", "Old");
  const replacement = directory("new", "New");
  let finishOld!: (value: LocalFileViewDirectory) => void;
  const oldNavigation = new Promise<LocalFileViewDirectory>(resolve => { finishOld = resolve; });
  let opened = 0, oldStarted = false;
  const port: LocalFilesBrowsePort = {
    source: "native_owner",
    open: async () => ({ view_ref: String(++opened), page_generation: 1 }),
    replace: async view => ({ ...view, page_generation: view.page_generation + 1 }),
    close: async view => { closed.push(`${view.view_ref}:${view.page_generation}`); },
    roots: async () => ({ roots: [{ key: "I", displayName: "I:\\", availability: "unchecked", selector: "opaque", kind: "logical_drive" }], after: null }),
    enter: async () => drive,
    list: async (view, request) => {
      reads.push(`${view.view_ref}:${request.directory_ref}`);
      return { directory_ref: request.directory_ref, revision: "r", next_cursor: null, entries: request.directory_ref === drive.entry_ref
        ? [view.view_ref === "1" ? old : replacement] : [] };
    },
    navigate: async view => {
      if (view.view_ref === "1") { oldStarted = true; return oldNavigation; }
      return { view: { ...view, page_generation: 2 }, directory: replacement };
    },
    parent: async view => ({ view: { ...view, page_generation: view.page_generation + 1 }, directory: drive }),
    refresh: async view => ({ view: { ...view, page_generation: view.page_generation + 1 }, directory: replacement }),
  };
  await act(async () => { root.render(<ConversationLocalFiles runtime={port} initialProjectPath="I:/Old" />); });
  assert.equal(oldStarted, true);
  await act(async () => { root.render(<ConversationLocalFiles runtime={port} initialProjectPath="I:/New" />); });
  assert.equal(doc.querySelector("header strong")?.textContent, "New");
  await act(async () => { finishOld({ view: { view_ref: "1", page_generation: 2 }, directory: old }); });
  assert.equal(doc.querySelector("header strong")?.textContent, "New");
  assert.deepEqual(reads, ["1:drive", "2:drive", "2:new"]);
  assert.deepEqual(closed, ["1:1", "1:2"]);
});
