import assert from "node:assert/strict";
import test from "node:test";
import type { LocalFileEntryView, LocalFileListPage, LocalFileRootView, LocalFileViewDirectory, LocalFileQualificationOutcome } from "../../../.tmp/yichen-contracts/index.js";
import type { LocalFilesBrowsePort, LocalFilesRoot } from "../src/platform/local-files-runtime.js";
import { LocalFilesBrowseBindingError, LocalFilesController } from "../src/modules/local-files/local-files-controller.js";
import { fileCommands, fileErrorText, fileGridWindow, fileRowWindow } from "../src/modules/local-files/local-files-presentation.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import { LocalFilesCutReference } from "../src/modules/local-files/local-files-cut-reference.js";

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}
const root: LocalFilesRoot = { key: "choice", displayName: "Disk", availability: "unchecked", selector: "opaque-choice" };
function drive(displayName: string, token: string): LocalFilesRoot {
  return { key: token, displayName, kind: "logical_drive", availability: "unchecked", selector: token };
}
function directory(name = "root"): LocalFileEntryView {
  return { entry_ref: name, display_name: name, kind: "directory", revision: "entry-r1", byte_length: null, allowed_actions: ["list", "create_file"] };
}
function page(ref = "root", entries = [directory("child")], cursor: string | null = null): LocalFileListPage {
  return { directory_ref: ref, revision: "page-r1", entries, next_cursor: cursor };
}
function fixture(overrides: Partial<LocalFilesBrowsePort> = {}, cutReference?: LocalFilesCutReference) {
  const calls: string[] = [];
  let id = 0;
  const runtime: LocalFilesBrowsePort = {
    source: "native_owner",
    open: async () => { calls.push("open"); return { view_ref: `view-${++id}`, page_generation: 1 }; },
    close: async view => { calls.push(`close:${view.view_ref}:${view.page_generation}`); },
    replace: async view => { calls.push("replace"); return { ...view, page_generation: view.page_generation + 1 }; },
    roots: async () => { calls.push("roots"); return { roots: [root], after: null }; },
    enter: async () => { calls.push("enter"); return directory(); },
    list: async (_view, request) => { calls.push(`list:${request.directory_ref}:${request.cursor}`); return page(request.directory_ref); },
    navigate: async (view, ref) => { calls.push(`navigate:${ref}`); return { view: { ...view, page_generation: view.page_generation + 1 }, directory: directory(ref) }; },
    refresh: async view => { calls.push("refresh"); return { view: { ...view, page_generation: view.page_generation + 1 }, directory: directory("fresh") }; },
    parent: async view => { calls.push("parent"); return { view: { ...view, page_generation: view.page_generation + 1 }, directory: directory() }; },
    ...overrides,
  };
  return { controller: new LocalFilesController(runtime, cutReference), calls };
}

test("an invalid or ambiguous initial project path leaves the original roots untouched", async () => {
  const disk = drive("I:\\", "choice-I");
  const otherDisk = drive("C:\\", "choice-C");
  for (const scenario of [
    { path: "I:project", roots: [disk] },
    { path: "\\\\server\\share\\project", roots: [disk] },
    { path: "I:\\parent\\..\\project", roots: [disk] },
    { path: "I:\\parent\\\\project", roots: [disk] },
    { path: "I:\\project", roots: [otherDisk] },
    { path: "I:\\project", roots: [disk, drive("I:\\", "duplicate-I")] },
    { path: "I:\\project", roots: [{ ...disk, availability: "unavailable" }] },
    { path: "I:\\project", roots: [disk], source: "remote" as const },
  ]) {
    const { controller, calls } = fixture({
      source: scenario.source ?? "native_owner", roots: async () => ({ roots: scenario.roots, after: null }),
    });
    await controller.start(scenario.path);
    assert.equal(controller.snapshot().locationKind, "roots");
    assert.equal(controller.snapshot().error, null);
    assert.deepEqual(controller.snapshot().roots, scenario.roots);
    assert.deepEqual(calls, ["open"], "no display-path authority is used to enter a root");
    controller.dispose();
  }
});

test("a missing or unreadable project directory resets the latest native page back to This PC", async () => {
  const disk = drive("I:\\", "choice-I");
  for (const unreadable of [false, true]) {
    const resets: number[] = [];
    const { controller, calls } = fixture({
      roots: async () => ({ roots: [disk], after: null }),
      home: async view => {
        resets.push(view.page_generation);
        return { ...view, page_generation: view.page_generation + 1 };
      },
      list: async (_view, request) => {
        if (request.directory_ref === "project") throw new Error("local_files.denied");
        return page(request.directory_ref, [directory(unreadable ? "project" : "Project")]);
      },
    });
    await controller.start("I:\\project");
    assert.equal(controller.snapshot().locationKind, "roots");
    assert.equal(controller.snapshot().directory, null);
    assert.deepEqual(controller.snapshot().roots, [disk]);
    assert.equal(controller.snapshot().error, null);
    assert.deepEqual(resets, [unreadable ? 2 : 1]);
    assert.deepEqual(calls, unreadable ? ["open", "enter", "navigate:project"] : ["open", "enter"]);
    controller.dispose();
  }
});

test("preview capture uses read-preview permission without borrowing download permission", async () => {
  const file: LocalFileEntryView = { entry_ref: "file", display_name: "note.txt", kind: "file", revision: "r1",
    byte_length: 4, allowed_actions: ["read_preview"] };
  const { controller } = fixture({ list: async (_view, request) => page(request.directory_ref, [file]) });
  await controller.start();
  await controller.enter(root);
  assert.equal(await controller.captureCurrentFile(file.entry_ref), null);
  const selected = await controller.captureCurrentPreview(file.entry_ref);
  assert.equal(selected?.entry.entry_ref, file.entry_ref);
  controller.dispose();
  assert.equal(await controller.captureCurrentPreview(file.entry_ref), null);
});

function until(controller: LocalFilesController, ready: () => boolean): Promise<void> {
  if (ready()) return Promise.resolve();
  return new Promise((resolve, reject) => {
    const timeout = setTimeout(() => { unsubscribe(); reject(new Error("controller state did not settle")); }, 30_000);
    const unsubscribe = controller.subscribe(() => {
      if (ready()) { clearTimeout(timeout); unsubscribe(); resolve(); }
    });
  });
}

function displayFile(index: number): LocalFileEntryView {
  return { entry_ref: `display-${index}`, display_selector: `selector-${index}`, display_name: `file-${index}.txt`,
    kind: "file", revision: "entry-r1", byte_length: 8, allowed_actions: [] };
}

function qualified(entry: LocalFileEntryView, observedRevision = entry.revision): LocalFileQualificationOutcome {
  return { status: "qualified", observed_revision: observedRevision, entry };
}

function pagedFixture(count: number) {
  const entries = Array.from({ length: count }, (_, index) => displayFile(index));
  const reads: Readonly<{ directory: string; count: number }>[] = [];
  const selectors: ReadonlyArray<string>[] = [];
  let qualifications = 0;
  const parent: LocalFileEntryView = { ...directory(), display_selector: "parent-selector", allowed_actions: ["list", "create_file", "move_rename"],
    mutation_actions: ["create_file"] };
  const { controller, calls } = fixture({ enter: async () => parent,
    list: async (_view, request) => {
      const offset = request.cursor === null ? 0 : Number(request.cursor);
      const batch = entries.slice(offset, offset + request.page_size);
      reads.push({ directory: request.directory_ref, count: batch.length });
      return page(request.directory_ref, batch, offset + batch.length < entries.length ? String(offset + batch.length) : null);
    },
    qualify: async (_view, requested) => {
      selectors.push([...requested]);
      qualifications += 1;
      return requested.map<LocalFileQualificationOutcome>(selector => {
        const display = selector === parent.display_selector ? parent : entries[Number(selector.slice("selector-".length))]!;
        return qualified({ ...display, entry_ref: `authority-${qualifications}-${selector}`, allowed_actions: display.kind === "directory"
          ? parent.allowed_actions : ["download", "delete", "move_rename"], mutation_actions: display.kind === "directory" ? ["create_file"] : ["delete", "move_rename"] });
      });
    },
  });
  return { controller, calls, reads, selectors, entries };
}

test("directory qualification binds the observed version while operations use the real handle version", async () => {
  const parent = { ...directory(), display_selector: "parent-selector" };
  const child = { ...directory("child-display"), display_selector: "child-selector" };
  const { controller } = fixture({ enter: async () => parent,
    list: async (_view, request) => page(request.directory_ref, [child]),
    qualify: async (_view, selectors) => selectors.map(selector => {
      const display = selector === parent.display_selector ? parent : child;
      return qualified({ ...display, entry_ref: `actual-${display.entry_ref}`, revision: `actual-${display.revision}` }, display.revision);
    }),
  });
  await controller.start(); await controller.enter(root);
  await controller.qualifyVisible([child.entry_ref]);
  assert.equal(controller.snapshot().error, null);
  assert.equal(controller.entryFor(child.entry_ref)?.revision, "actual-entry-r1");
  assert.equal(controller.snapshot().page?.entries[0]?.revision, "entry-r1");
  const operation = await controller.qualifyForOperation(child.entry_ref);
  assert.equal(operation?.directory?.revision, "actual-entry-r1");
  assert.equal(operation?.page?.entries[0]?.revision, "actual-entry-r1");
  assert.equal(controller.snapshot().directory?.revision, "entry-r1");
  controller.dispose();
});

test("native signed directory click navigates once without operation qualification or an old ref", async () => {
  const parent = { ...directory(), display_selector: "parent-selector" };
  const child = { ...directory("child-display"), display_selector: "child-selector" };
  const fresh = { ...directory("fresh-child"), revision: "actual-current-version" };
  const selectors: string[] = [];
  const { controller, calls } = fixture({ enter: async () => parent,
    list: async (_view, request) => page(request.directory_ref, request.directory_ref === parent.entry_ref ? [child] : []),
    qualify: async () => { throw new Error("read-only navigation must not qualify for an operation"); },
    navigateDisplay: async (view, selector) => {
      selectors.push(selector);
      return { view: { ...view, page_generation: view.page_generation + 1 }, directory: fresh };
    },
  });
  await controller.start(); await controller.enter(root);
  await controller.navigate(child);
  assert.deepEqual(selectors, [child.display_selector]);
  assert.equal(calls.some(call => call.startsWith("navigate:")), false);
  assert.equal(controller.snapshot().directory, fresh);
  assert.equal(controller.snapshot().page?.directory_ref, fresh.entry_ref);
  assert.equal(controller.snapshot().error, null);
  controller.dispose();
});

test("a changed child retires only its authority without a global directory warning", async () => {
  const parent = { ...directory(), display_selector: "parent-selector" };
  const entries = [displayFile(0), displayFile(1)];
  let changed = false;
  let clock = 1000;
  let calls = 0;
  const now = Date.now;
  Date.now = () => clock;
  const { controller } = fixture({ enter: async () => parent,
    list: async (_view, request) => page(request.directory_ref, entries),
    qualify: async (_view, selectors) => {
      calls += 1;
      return selectors.map<LocalFileQualificationOutcome>(selector => {
        if (changed && selector === entries[0]!.display_selector) return { status: "changed", display_selector: selector };
        const display = selector === parent.display_selector ? parent : entries.find(row => row.display_selector === selector)!;
        return qualified({ ...display, entry_ref: `qualified-${calls}-${selector}`,
          allowed_actions: display.kind === "directory" ? ["list", "create_file"] : ["download", "delete"],
          mutation_actions: display.kind === "directory" ? ["create_file"] : ["delete"] });
      });
    },
  });
  try {
    await controller.start(); await controller.enter(root);
    await controller.qualifyVisible(entries.map(row => row.entry_ref));
    assert.ok(entries.every(row => controller.captureFile(row.entry_ref) !== null));
    const display = controller.snapshot();
    clock += 240001;
    changed = true;
    await controller.qualifyVisible(entries.map(row => row.entry_ref));
    assert.equal(controller.snapshot().page, display.page);
    assert.equal(controller.snapshot().notice, null);
    assert.equal(controller.snapshot().error, null);
    assert.equal(controller.captureFile(entries[0]!.entry_ref), null);
    assert.equal(controller.isDenied(entries[0]!.entry_ref), false);
    assert.notEqual(controller.captureFile(entries[1]!.entry_ref), null);
    const count = calls;
    await controller.qualifyVisible(entries.map(row => row.entry_ref));
    assert.equal(calls, count, "background rendering cannot spin on a changed child");
    assert.equal(await controller.qualifyForOperation(entries[0]!.entry_ref), null);
    assert.match(controller.snapshot().notice!, /此项目当前无法核对/);
    assert.equal(controller.snapshot().page, display.page);
    assert.notEqual(controller.captureFile(entries[1]!.entry_ref), null);
    changed = false;
    await controller.refresh();
    await controller.qualifyVisible(entries.map(row => row.entry_ref));
    assert.equal(controller.snapshot().notice, null);
    assert.notEqual(controller.captureFile(entries[0]!.entry_ref), null, "a newly observed page can qualify again");
  } finally {
    controller.dispose();
    Date.now = now;
  }
});

test("visible Conflict keeps immutable display and revokes every cached operation while explicit qualification stays strict", async () => {
  const parent = { ...directory(), display_selector: "parent-selector" };
  const entries = [displayFile(0), displayFile(1), displayFile(2)];
  const legacy: LocalFileEntryView = { entry_ref: "legacy", display_name: "legacy.txt", kind: "file", revision: "entry-r1",
    byte_length: 8, allowed_actions: ["download", "delete"], mutation_actions: ["delete"] };
  let conflict = false;
  let qualifications = 0;
  const { controller } = fixture({ enter: async () => parent,
    list: async (_view, request) => page(request.directory_ref, [...entries, legacy]),
    qualify: async (_view, selectors) => {
      qualifications += 1;
      if (conflict) throw new DesktopRuntimeError("local_files.conflict", "fixture");
      return selectors.map(selector => {
        const display = selector === parent.display_selector ? parent : entries.find(row => row.display_selector === selector)!;
        return qualified({ ...display, entry_ref: `qualified-${selector}`,
          allowed_actions: display.kind === "directory" ? ["list", "create_file", "move_rename"] : ["download", "delete", "move_rename"],
          mutation_actions: display.kind === "directory" ? ["create_file"] : ["delete", "move_rename"] });
      });
    },
  });
  await controller.start(); await controller.enter(root);
  await controller.qualifyForOperation(entries[0]!.entry_ref);
  await controller.qualifyVisible(entries.slice(0, 2).map(row => row.entry_ref));
  assert.notEqual(controller.captureFile(entries[0]!.entry_ref), null);
  assert.notEqual(controller.captureFile(entries[1]!.entry_ref), null);
  assert.equal(controller.operationSnapshot().directory?.allowed_actions.includes("create_file"), true);
  const before = controller.snapshot();
  conflict = true;
  await controller.qualifyVisible(entries.map(row => row.entry_ref));
  assert.equal(controller.snapshot().error, null);
  assert.equal(controller.snapshot().page, before.page);
  assert.equal(controller.snapshot().directory, before.directory);
  assert.equal(controller.snapshot().trail, before.trail);
  assert.equal(controller.snapshot().generation, before.generation);
  assert.notEqual(controller.snapshot().notice, null);
  for (const row of [...entries, legacy]) {
    assert.equal(controller.captureFile(row.entry_ref), null);
    assert.equal(controller.entryFor(row.entry_ref)?.allowed_actions.includes("delete"), false);
    assert.equal(controller.isDenied(row.entry_ref), false, "a version conflict is not permission denial");
  }
  const operation = controller.operationSnapshot();
  assert.equal(operation.directory?.allowed_actions.includes("create_file"), false);
  assert.ok(operation.page?.entries.every(row => row.allowed_actions.every(action => action === "list")));
  const count = qualifications;
  await controller.qualifyVisible(entries.map(row => row.entry_ref));
  assert.equal(qualifications, count, "render-driven qualification cannot retry the conflicted page");
  assert.equal(await controller.qualifyForOperation(entries[0]!.entry_ref), null);
  assert.notEqual(controller.snapshot().error, null, "an explicit operation still requires the strict version");
  assert.equal(controller.snapshot().page, null);
  controller.dispose();
});

test("explicit strict qualification after a visible Conflict restores only its requested operation authority", async () => {
  const parent = { ...directory(), display_selector: "parent-selector" };
  const entries = [displayFile(0), displayFile(1)];
  let conflict = true;
  let qualifications = 0;
  const { controller } = fixture({ enter: async () => parent,
    list: async (_view, request) => page(request.directory_ref, entries),
    qualify: async (_view, selectors) => {
      qualifications += 1;
      if (conflict) throw new DesktopRuntimeError("local_files.conflict", "fixture");
      return selectors.map(selector => {
        const display = selector === parent.display_selector ? parent : entries.find(row => row.display_selector === selector)!;
        return qualified({ ...display, entry_ref: `fresh-${selector}`, allowed_actions: display.kind === "directory"
          ? ["list", "create_file"] : ["download", "delete"], mutation_actions: display.kind === "directory" ? ["create_file"] : ["delete"] });
      });
    },
  });
  await controller.start(); await controller.enter(root);
  await controller.qualifyVisible(entries.map(row => row.entry_ref));
  const display = controller.snapshot();
  conflict = false;
  const operation = await controller.qualifyForOperation(entries[0]!.entry_ref);
  assert.equal(controller.snapshot().page, display.page);
  assert.equal(controller.snapshot().directory, display.directory);
  assert.equal(operation?.directory?.allowed_actions.includes("create_file"), true);
  assert.notEqual(controller.captureFile(entries[0]!.entry_ref), null);
  assert.equal(controller.captureFile(entries[1]!.entry_ref), null);
  assert.deepEqual(operation?.page?.entries.map(row => row.entry_ref), [`fresh-${entries[0]!.display_selector}`]);
  await controller.qualifyVisible(entries.map(row => row.entry_ref));
  assert.equal(qualifications, 2, "fresh explicit authority does not restart background qualification on the old display page");
  controller.dispose();
});

test("a visible Conflict invalidates an old continuation rejection without clearing immutable display", async () => {
  const display = displayFile(0);
  const started = deferred<void>();
  const old = deferred<LocalFileListPage>();
  let reads = 0;
  const { controller } = fixture({
    list: async (_view, request) => {
      reads += 1;
      if (request.cursor === null) return page(request.directory_ref, [display], "old-cursor");
      started.resolve(); return old.promise;
    },
    qualify: async () => { throw new DesktopRuntimeError("local_files.conflict", "fixture"); },
  });
  await controller.start(); await controller.enter(root);
  const continuing = controller.more();
  await started.promise;
  const before = controller.snapshot();
  await controller.qualifyVisible([display.entry_ref]);
  const preserved = controller.snapshot();
  assert.equal(preserved.page, before.page);
  assert.equal(preserved.generation, before.generation, "qualification invalidation does not replace the display generation");
  assert.notEqual(preserved.notice, null);
  old.reject(new DesktopRuntimeError("local_files.unavailable", "obsolete-continuation"));
  await continuing;
  assert.equal(controller.snapshot(), preserved, "the older qualification epoch cannot clear or append display on failure");
  assert.equal(controller.snapshot().error, null);
  assert.equal(controller.snapshot().enumerating, false);
  assert.equal(controller.captureFile(display.entry_ref), null);
  await controller.more();
  assert.equal(reads, 2, "the invalidated continuation is not retried");
  controller.dispose();
});

test("a continuation failure in the current qualification epoch still fails closed", async () => {
  const started = deferred<void>();
  const result = deferred<LocalFileListPage>();
  const { controller } = fixture({ list: async (_view, request) => {
    if (request.cursor === null) return page(request.directory_ref, [displayFile(0)], "current-cursor");
    started.resolve(); return result.promise;
  } });
  await controller.start(); await controller.enter(root);
  const continuing = controller.more();
  await started.promise;
  const failure = new DesktopRuntimeError("local_files.denied", "current-continuation");
  result.reject(failure);
  await continuing;
  assert.equal(controller.snapshot().error, failure);
  assert.equal(controller.snapshot().page, null);
  assert.equal(controller.snapshot().directory, null);
  assert.deepEqual(controller.snapshot().trail, []);
  controller.dispose();
});

test("a remote signed directory still uses strict qualification and never the local owner display command", async () => {
  const parent = { ...directory(), display_selector: "parent-selector" };
  const child = { ...directory("child-display"), display_selector: "child-selector" };
  let qualifications = 0;
  const { controller, calls } = fixture({ source: "remote", enter: async () => parent,
    list: async (_view, request) => page(request.directory_ref, [child]),
    qualify: async (_view, selectors) => {
      qualifications += 1;
      return selectors.map(selector => qualified({ ...(selector === parent.display_selector ? parent : child), entry_ref: `qualified-${selector}` }));
    },
    navigateDisplay: async () => { throw new Error("remote projections cannot call local display navigation"); },
  });
  await controller.start(); await controller.enter(root);
  await controller.navigate(child);
  assert.equal(qualifications, 1);
  assert.ok(calls.includes("navigate:qualified-child-selector"));
  assert.equal(controller.snapshot().error, null);
  controller.dispose();
});

test("a queued operation cannot consume qualifications invalidated by a visible Conflict", async () => {
  const parent = { ...directory(), display_selector: "parent-selector" };
  const display = displayFile(0);
  const entered = deferred<void>();
  const result = deferred<LocalFileQualificationOutcome[]>();
  let calls = 0;
  const { controller } = fixture({ enter: async () => parent,
    list: async (_view, request) => page(request.directory_ref, [display]),
    qualify: () => { calls += 1; entered.resolve(); return result.promise; },
  });
  await controller.start(); await controller.enter(root);
  const visible = controller.qualifyVisible([display.entry_ref]);
  await entered.promise;
  const operation = controller.qualifyForOperation(display.entry_ref);
  result.reject(new DesktopRuntimeError("local_files.conflict", "fixture"));
  await visible;
  assert.equal(await operation, null);
  assert.equal(calls, 1, "the queued old qualification epoch must not issue a new request");
  assert.equal(controller.snapshot().error, null);
  assert.notEqual(controller.snapshot().page, null);
  assert.equal(controller.captureFile(display.entry_ref), null);
  controller.dispose();
});

test("signed navigation owns its generation before an in-flight visible qualification settles", async () => {
  for (const errorFirst of [true, false]) {
    const parent = { ...directory(), display_selector: "parent-selector" };
    const child = { ...directory("child-display"), display_selector: "child-selector" };
    const fresh = directory("current-child");
    const started = deferred<void>();
    const old = deferred<LocalFileQualificationOutcome[]>();
    const navigation = deferred<LocalFileViewDirectory>();
    let qualifications = 0;
    let nextView = { view_ref: "view-1", page_generation: 2 };
    const { controller, calls } = fixture({ enter: async () => parent,
      list: async (_view, request) => page(request.directory_ref, request.directory_ref === parent.entry_ref ? [child] : []),
      qualify: () => { qualifications += 1; started.resolve(); return old.promise; },
      navigateDisplay: (view, selector) => {
        assert.equal(selector, child.display_selector);
        nextView = { ...view, page_generation: view.page_generation + 1 };
        return navigation.promise;
      },
    });
    await controller.start(); await controller.enter(root);
    const generation = controller.snapshot().generation;
    const visible = controller.qualifyVisible([child.entry_ref]);
    await started.promise;
    const navigating = controller.navigate(child);
    assert.equal(controller.snapshot().phase, "directory");
    assert.equal(controller.snapshot().generation, generation + 1);
    if (errorFirst) { old.reject(new DesktopRuntimeError("local_files.conflict", "fixture")); await visible; }
    navigation.resolve({ view: nextView, directory: fresh });
    await navigating;
    if (!errorFirst) { old.reject(new DesktopRuntimeError("local_files.conflict", "fixture")); await visible; }
    assert.equal(controller.snapshot().error, null);
    assert.equal(controller.snapshot().notice, null);
    assert.equal(controller.snapshot().directory, fresh);
    assert.equal(controller.snapshot().page?.directory_ref, fresh.entry_ref);
    assert.equal(qualifications, 1);
    assert.equal(calls.some(call => call.startsWith("navigate:")), false);
    controller.dispose();
  }
});

test("qualification never accepts a wrong observation, selector, kind, or changed file version", async () => {
  for (const fault of ["observation", "selector", "kind", "file_version"]) {
    const display = displayFile(0);
    const { controller } = fixture({ list: async (_view, request) => page(request.directory_ref, [display]),
      qualify: async () => [qualified({ ...display, entry_ref: "actual-file",
        display_selector: fault === "selector" ? "wrong-selector" : display.display_selector!,
        kind: fault === "kind" ? "directory" : "file",
        revision: fault === "file_version" ? "changed-file-version" : display.revision },
      fault === "observation" ? "wrong-observation" : display.revision)],
    });
    await controller.start(); await controller.enter(root);
    await controller.qualifyVisible([display.entry_ref]);
    assert.notEqual(controller.snapshot().error, null, fault);
    const error = controller.snapshot().error;
    assert.ok(error instanceof LocalFilesBrowseBindingError);
    assert.equal(error.reason, fault === "observation" ? "observed_revision" : fault === "file_version" ? "file_revision" : fault);
    assert.deepEqual(Object.keys(error), ["reason"], "renderer diagnostics retain no selectors or versions");
    assert.equal(controller.snapshot().page, null, fault);
    assert.equal(controller.captureFile(display.entry_ref), null, fault);
    controller.dispose();
  }
});

test("a denied visible child keeps healthy rows, parent and refresh while retiring its previous authority", async () => {
  const parent = { ...directory(), display_selector: "parent-selector" };
  const entries = [displayFile(0), displayFile(1)];
  let deny = true;
  let callsToQualify = 0;
  const { controller, calls } = fixture({ enter: async () => parent,
    list: async (_view, request) => page(request.directory_ref, entries),
    qualify: async (_view, selectors) => {
      callsToQualify += 1;
      return selectors.map(selector => deny && selector === entries[1]!.display_selector
        ? { status: "denied" as const, display_selector: selector }
        : qualified({ ...(selector === parent.display_selector ? parent : entries.find(entry => entry.display_selector === selector)!),
          entry_ref: `authority-${selector}`, allowed_actions: ["list", "download"], mutation_actions: [] }));
    },
  });
  await controller.start();
  await controller.enter(root);
  await controller.qualifyVisible(entries.map(entry => entry.entry_ref));
  assert.notEqual(controller.captureFile(entries[0]!.entry_ref), null);
  assert.equal(controller.captureFile(entries[1]!.entry_ref), null);
  assert.equal(controller.snapshot().error, null);
  assert.deepEqual(controller.snapshot().page?.entries, entries, "mixed automatic qualification keeps the entire displayed page");
  deny = false;
  await controller.qualifyForOperation(entries[1]!.entry_ref);
  assert.notEqual(controller.captureFile(entries[1]!.entry_ref), null);
  deny = true;
  assert.equal(await controller.qualifyForOperation(entries[1]!.entry_ref), null);
  assert.equal(controller.captureFile(entries[1]!.entry_ref), null);
  assert.equal(controller.isDenied(entries[1]!.entry_ref), true);
  assert.deepEqual(controller.entryFor(entries[1]!.entry_ref)?.allowed_actions, []);
  assert.deepEqual(controller.entryFor(entries[1]!.entry_ref)?.mutation_actions, []);
  assert.notEqual(controller.captureFile(entries[0]!.entry_ref), null);
  assert.equal(controller.snapshot().error, null);
  assert.equal(controller.snapshot().directory?.entry_ref, parent.entry_ref);
  assert.deepEqual(controller.snapshot().trail, [parent]);
  assert.deepEqual(controller.snapshot().page?.entries, entries);
  const before = callsToQualify;
  await controller.qualifyVisible(entries.map(entry => entry.entry_ref));
  assert.equal(callsToQualify, before, "denied observations are cached rather than retried in a render loop");
  deny = false;
  assert.notEqual(await controller.qualifyForOperation(entries[1]!.entry_ref), null);
  assert.equal(controller.isDenied(entries[1]!.entry_ref), false, "explicit fresh success can restore actions");
  await controller.refresh();
  assert.ok(calls.includes("refresh"));
  assert.equal(calls.filter(call => call === "roots").length, 1, "refresh stays in the parent instead of Home");
  controller.dispose();
});

test("whole-request errors and invalid qualification alignment still fail closed", async () => {
  const display = displayFile(0);
  for (const result of ["denied", "not_found", "conflict", "stale_reference", "storage_integrity", "unavailable", "unknown",
    "misaligned", "missing", "parent_denied"]) {
    const parent = { ...directory(), display_selector: "parent-selector" };
    const { controller } = fixture({ enter: async () => parent,
      list: async (_view, request) => page(request.directory_ref, [display]),
      qualify: async (_view, selectors) => {
        if (result === "missing") return [];
        if (result === "misaligned") return [{ status: "denied", display_selector: "wrong-selector" }];
        if (result === "parent_denied") return selectors.map(selector => ({ status: "denied", display_selector: selector }));
        throw new DesktopRuntimeError(`local_files.${result}`, "fixture");
      },
    });
    await controller.start(); await controller.enter(root);
    if (result === "parent_denied" || result === "conflict") await controller.qualifyForOperation(display.entry_ref);
    else await controller.qualifyVisible([display.entry_ref]);
    assert.notEqual(controller.snapshot().error, null, result);
    assert.equal(controller.snapshot().page, null, result);
    assert.equal(controller.captureFile(display.entry_ref), null, result);
    controller.dispose();
  }
});

test("native transfer readiness follows the real directory view and drops on close without any task cancellation", async () => {
  const late = deferred<LocalFileListPage>();
  const { controller, calls } = fixture({ list: () => late.promise });
  assert.equal(controller.hasCurrentDirectoryView(), false);
  await controller.start();
  assert.equal(controller.hasCurrentDirectoryView(), false);
  const enter = controller.enter(root);
  assert.equal(controller.hasCurrentDirectoryView(), false);
  late.resolve(page());
  await enter;
  assert.equal(controller.hasCurrentDirectoryView(), true);
  controller.dispose();
  assert.equal(controller.hasCurrentDirectoryView(), false, "cached page metadata is not a live lease");
  assert.deepEqual(calls.filter(call => call.startsWith("close:")), ["close:view-1:1"]);
  assert.equal(calls.some(call => call.includes("cancel") || call.includes("transfer")), false);
});

test("cut retains one original source view while subsequent browsing uses only the independent fork", async () => {
  const clipboard = new LocalFilesCutReference();
  const resolved: LocalFileRootView = { root_id: "actual-root", security_generation: 1, label: "Disk", kind: "local_volume",
    availability: "available", entry_ref: null, supported_actions: ["list", "move_rename"] };
  const source: LocalFileEntryView = { entry_ref: "original-file", display_name: "说明.txt", kind: "file", revision: "source-r1",
    byte_length: 8, allowed_actions: ["move_rename"], mutation_actions: ["move_rename"] };
  const forks: unknown[] = [];
  const sourceDirectory = { ...directory(), allowed_actions: ["list", "move_rename"] as LocalFileEntryView["allowed_actions"] };
  const { controller, calls } = fixture({ enter: async () => sourceDirectory,
    list: async (view, request) => ({ ...page(request.directory_ref, view.view_ref === "view-1" ? [source] : [directory("child")]), resolved_root: resolved }),
    fork: async view => { forks.push(view); return { view: { view_ref: "fork-1", page_generation: 1 },
      directory: { ...sourceDirectory, entry_ref: "fresh-fork-directory" }, resolved_root: resolved }; },
  }, clipboard);
  await controller.start();
  await controller.enter(root);
  assert.equal(controller.canCut(source.entry_ref), true);
  assert.equal(await controller.cut(source.entry_ref), true);
  assert.deepEqual(forks, [{ view_ref: "view-1", page_generation: 1 }]);
  assert.deepEqual(clipboard.snapshot()?.view, { view_ref: "view-1", page_generation: 1 });
  assert.equal(clipboard.snapshot()?.entry.entry_ref, "original-file");
  assert.equal(clipboard.snapshot()?.directory.entry_ref, "root");
  assert.equal(controller.snapshot().directory?.entry_ref, "fresh-fork-directory");
  assert.equal(controller.snapshot().page?.entries.some(entry => entry.entry_ref === source.entry_ref), false);
  assert.equal(calls.some(call => call.startsWith("close:view-1")), false);
  await controller.navigate(directory("child"));
  assert.equal(clipboard.snapshot()?.view.page_generation, 1);
  await controller.home();
  assert.equal(calls.includes("close:fork-1:2"), true);
  assert.notEqual(clipboard.snapshot(), null);
  const another = fixture({}, clipboard);
  await another.controller.start();
  another.controller.dispose();
  assert.notEqual(clipboard.snapshot(), null);
  controller.dispose();
  assert.equal(clipboard.snapshot(), null);
  assert.equal(calls.filter(call => call === "close:view-1:1").length, 1);
});

test("late or refused fork retains no clipboard source, releases late views and never changes the target", async () => {
  const clipboard = new LocalFilesCutReference();
  const late = deferred<LocalFileViewDirectory>();
  const resolved: LocalFileRootView = { root_id: "actual-root", security_generation: 1, label: "Disk", kind: "local_volume",
    availability: "available", entry_ref: null, supported_actions: ["list", "move_rename"] };
  const source: LocalFileEntryView = { ...directory("movable"), mutation_actions: ["move_rename"], allowed_actions: ["list", "move_rename"] };
  const { controller, calls } = fixture({ enter: async () => ({ ...directory(), allowed_actions: ["list", "move_rename"] }),
    list: async (_view, request) => ({ ...page(request.directory_ref, [source]), resolved_root: resolved }), fork: () => late.promise }, clipboard);
  await controller.start();
  await controller.enter(root);
  const cutting = controller.cut(source.entry_ref);
  await controller.home();
  late.resolve({ view: { view_ref: "late-fork", page_generation: 1 }, directory: directory("must-not-enter"), resolved_root: resolved });
  assert.equal(await cutting, false);
  assert.equal(clipboard.snapshot(), null);
  assert.equal(controller.snapshot().directory, null);
  assert.equal(controller.snapshot().error, null);
  assert.ok(calls.includes("close:late-fork:1"));
  controller.dispose();
  const refused = fixture({ enter: async () => ({ ...directory(), allowed_actions: ["list", "move_rename"] }),
    list: async (_view, request) => ({ ...page(request.directory_ref, [source]), resolved_root: resolved }),
    fork: async () => { throw new Error("local_files.denied"); } }, clipboard);
  await refused.controller.start();
  await refused.controller.enter(root);
  assert.equal(await refused.controller.cut(source.entry_ref), false);
  assert.equal(clipboard.snapshot(), null);
  assert.equal(refused.controller.snapshot().page, null);
  assert.equal(refused.controller.snapshot().phase, "idle");
  assert.match(fileErrorText(refused.controller.snapshot().error), /权限/);
  refused.controller.dispose();
});

test("clicked browse pages alone project the bound root; choices and labels never become identity", async () => {
  const resolved: LocalFileRootView = { root_id: "bound-not-choice", label: "Disk", kind: "local_volume",
    security_generation: 3, availability: "available", entry_ref: "root", supported_actions: ["list", "mkdir"] };
  const { controller, calls } = fixture({ list: async (_view, request) => ({ ...page(request.directory_ref),
    resolved_root: { ...resolved, entry_ref: request.directory_ref === "root" ? "root" : null } }) });
  await controller.start();
  assert.equal(controller.snapshot().resolvedRoot, null);
  assert.deepEqual(calls, ["open", "roots"]);
  await controller.enter(root);
  assert.equal(controller.snapshot().resolvedRoot?.root_id, "bound-not-choice");
  assert.deepEqual(controller.snapshot().supportedActions, ["list", "mkdir"]);
  await controller.navigate(directory("child"));
  assert.equal(controller.snapshot().resolvedRoot?.entry_ref, null);
  assert.equal(controller.snapshot().resolvedRoot?.root_id, "bound-not-choice");
  await controller.home();
  assert.equal(controller.snapshot().resolvedRoot, null);
  assert.equal(controller.snapshot().supportedActions, null);
  assert.equal(calls.filter(call => call === "enter").length, 1);
  controller.dispose();
});

test("only the current owner refresh location-change code opens fresh This PC and clears old display refs", async () => {
  const { controller, calls } = fixture({ refresh: async () => { throw new DesktopRuntimeError("local_files.browse_location_changed", "local-files"); } });
  await controller.start();
  await controller.enter(root);
  controller.select("child");
  await controller.refresh();
  assert.equal(controller.snapshot().phase, "idle");
  assert.equal(controller.snapshot().directory, null);
  assert.equal(controller.snapshot().page, null);
  assert.equal(controller.snapshot().selectedRef, null);
  assert.equal(controller.snapshot().rootsAfter, null);
  assert.deepEqual(controller.snapshot().trail, []);
  assert.match(controller.snapshot().notice!, /位置已变化/);
  assert.equal(controller.snapshot().error, null);
  assert.equal(calls.filter(call => call === "open").length, 2);
  assert.equal(calls.filter(call => call.startsWith("list:")).length, 1);
  assert.ok(calls.includes("close:view-1:1"));
  controller.dispose();
});

test("ordinary read failures, remote location errors and late refresh errors never trigger location recovery", async () => {
  for (const [source, code] of [["native_owner", "local_files.unavailable"], ["native_owner", "local_files.conflict"],
    ["native_owner", "local_files.stale_reference"], ["native_owner", "local_files.denied"],
    ["remote", "local_files.browse_location_changed"]] as const) {
    const { controller, calls } = fixture({ source, refresh: async () => { throw new DesktopRuntimeError(code, "local-files"); } });
    await controller.start();
    await controller.enter(root);
    await controller.refresh();
    assert.equal(calls.filter(call => call === "open").length, 1);
    assert.equal(controller.snapshot().notice, null);
    assert.notEqual(controller.snapshot().error, null);
    controller.dispose();
  }
  const late = deferred<LocalFileViewDirectory>();
  const { controller, calls } = fixture({ refresh: () => late.promise });
  await controller.start();
  await controller.enter(root);
  const refreshing = controller.refresh();
  await controller.home();
  late.reject(new Error("local_files.browse_location_changed"));
  await refreshing;
  assert.equal(calls.filter(call => call === "open").length, 2);
  assert.equal(controller.snapshot().notice, null);
  assert.equal(controller.snapshot().error, null);
  controller.dispose();
});

test("roots do not enter or prefetch; one successful opaque trail and native parent per view", async () => {
  const { controller, calls } = fixture();
  await controller.start();
  assert.deepEqual(calls, ["open", "roots"]);
  await controller.parent();
  assert.equal(calls.includes("parent"), false);
  await controller.enter(root);
  assert.deepEqual(calls.slice(2), ["enter", "list:root:null"]);
  assert.equal(controller.snapshot().trail.length, 1);
  await controller.navigate(directory("unseen"));
  assert.equal(controller.snapshot().trail.length, 1);
  await controller.navigate(directory("child"));
  assert.deepEqual(controller.snapshot().trail.map(item => item.display_name), ["root", "child"]);
  await controller.parent();
  assert.deepEqual(controller.snapshot().trail.map(item => item.display_name), ["root"]);
  assert.equal(calls.filter(call => call === "parent").length, 1);
  controller.dispose();
});

test("native sidebar drives use freshly scoped choices and list the returned target, not Home", async () => {
  const first = drive("C:\\", "c-old");
  const oldOther = drive("D:\\", "d-old");
  const freshOther = drive(oldOther.displayName, "d-fresh");
  const driveEntries = new Map([[first.selector, directory("opaque-c")], [freshOther.selector, directory("opaque-d")]]);
  const trace: string[] = [];
  const { controller, calls } = fixture({
    roots: async view => {
      trace.push(`roots:${view.page_generation}`);
      return { roots: view.page_generation === 1 ? [first, oldOther] : [drive(first.displayName, "c-fresh"), freshOther], after: null };
    },
    enter: async (view, choice) => {
      trace.push(`enter:${view.page_generation}:${choice.selector}`);
      const target = driveEntries.get(choice.selector);
      assert.ok(target, "only a currently issued opaque choice may be entered");
      return target;
    },
    list: async (view, request) => {
      trace.push(`list:${view.page_generation}:${request.directory_ref}`);
      return page(request.directory_ref, request.directory_ref === "opaque-c" ? [directory("child")] : []);
    },
  });
  await controller.start();
  assert.deepEqual(trace, ["roots:1"]);
  await controller.openNativeDrive(first.key);
  await controller.navigate(directory("child"));
  const switching = controller.openNativeDrive(oldOther.key);
  assert.equal(controller.snapshot().locationKind, "directory");
  assert.deepEqual(controller.snapshot().roots, []);
  await switching;
  assert.deepEqual(trace, ["roots:1", "enter:1:c-old", "list:1:opaque-c", "list:2:child", "roots:3", "enter:3:d-fresh", "list:3:opaque-d"]);
  assert.deepEqual(calls, ["open", "navigate:child", "replace"]);
  assert.deepEqual(controller.snapshot().trail.map(entry => entry.entry_ref), ["opaque-d"]);
  assert.equal(controller.snapshot().page?.directory_ref, "opaque-d");
  assert.equal(controller.snapshot().driveKey, freshOther.key);
  assert.ok(controller.snapshot().navigationRoots.every(choice => !("selector" in choice)));
  controller.dispose();
});

test("missing, ambiguous and unavailable drive slots fail without choosing a replacement or showing drives", async () => {
  const first = drive("C:\\", "first");
  const selected = drive("D:\\", "old-choice");
  const fresh = drive(selected.displayName, "fresh-choice");
  for (const roots of [[], [fresh, { ...fresh, key: "duplicate", selector: "duplicate" }], [{ ...fresh, availability: "unavailable" }]]) {
    const { controller, calls } = fixture({ roots: async view => ({ roots: view.page_generation === 1 ? [first, selected] : roots, after: null }) });
    await controller.start();
    await controller.enter(first);
    await controller.openNativeDrive(selected.key);
    assert.notEqual(controller.snapshot().error, null);
    assert.equal(controller.snapshot().locationKind, "directory");
    assert.equal(controller.snapshot().page, null);
    assert.deepEqual(controller.snapshot().roots, []);
    assert.deepEqual(calls, ["open", "enter", "list:root:null", "replace"]);
    controller.dispose();
  }
});

test("a late drive query cannot enter its target after Home or into another controller's source", async () => {
  for (const leave of ["home", "dispose"] as const) {
    const first = drive("C:\\", "c-before");
    const second = drive("D:\\", "d-before");
    const late = deferred<{ roots: LocalFilesRoot[]; after: null }>();
    const issued = deferred<void>();
    const { controller, calls } = fixture({
      home: async view => ({ ...view, page_generation: view.page_generation + 1 }),
      roots: async view => {
        if (view.page_generation === 2) { issued.resolve(); return late.promise; }
        return { roots: view.page_generation === 1 ? [first, second] : [drive(first.displayName, "c-home")], after: null };
      },
    });
    await controller.start();
    await controller.enter(first);
    const switching = controller.openNativeDrive(second.key);
    await issued.promise;
    if (leave === "home") await controller.home(); else controller.dispose();
    const remote = fixture({ source: "remote", roots: async () => ({ roots: [second], after: null }) });
    await remote.controller.start();
    const current = controller.snapshot();
    const remoteState = remote.controller.snapshot();
    late.resolve({ roots: [drive(second.displayName, "d-late")], after: null });
    await switching;
    await remote.controller.openNativeDrive(second.key);
    assert.equal(controller.snapshot(), current);
    assert.equal(remote.controller.snapshot(), remoteState);
    assert.equal(calls.filter(call => call === "enter").length, 1);
    assert.deepEqual(remote.calls, ["open"]);
    remote.controller.dispose();
    controller.dispose();
  }
});

test("selecting a trail ancestor traverses only native parent leases and lists only the selected level", async () => {
  const listCalls: string[] = [];
  const parentGenerations: number[] = [];
  const child = { ...directory("child-ref"), display_name: "Repeated" };
  const grandchild = { ...directory("grandchild-ref"), display_name: "Repeated" };
  const { controller, calls } = fixture({
    list: async (view, request) => {
      listCalls.push(`${view.page_generation}:${request.directory_ref}`);
      return page(request.directory_ref, request.directory_ref === "root" ? [child] : request.directory_ref === child.entry_ref ? [grandchild] : []);
    },
    parent: async view => {
      parentGenerations.push(view.page_generation);
      return { view: { ...view, page_generation: view.page_generation + 1 },
        directory: directory(view.page_generation === 3 ? "native-parent" : "native-drive") };
    },
  });
  await controller.start(); await controller.enter(root);
  await controller.navigate(child); await controller.navigate(grandchild);
  await controller.openNativeDrive(root.key);
  assert.deepEqual(parentGenerations, [3, 4]);
  assert.deepEqual(listCalls, ["1:root", "2:child-ref", "3:grandchild-ref", "5:native-drive"]);
  assert.deepEqual(calls, ["open", "roots", "enter", "navigate:child-ref", "navigate:grandchild-ref"]);
  assert.deepEqual(controller.snapshot().trail.map(entry => entry.entry_ref), ["native-drive"]);
  assert.equal(controller.snapshot().page?.directory_ref, "native-drive");
  controller.dispose();
});

test("navigation denial and a changed route do not fall back to the drive list", async () => {
  for (const code of ["local_files.denied", "local_files.browse_location_changed", "identity.authentication_required"]) {
    const failure = new DesktopRuntimeError(code, "fixture");
    const { controller, calls } = fixture({ navigate: async () => { throw failure; } });
    await controller.start(); await controller.enter(root);
    await controller.navigate(directory("child"));
    const failed = controller.snapshot();
    assert.equal(failed.error, failure);
    assert.equal(failed.locationKind, "directory");
    assert.equal(failed.page, null);
    assert.deepEqual(failed.roots, []);
    assert.doesNotMatch(fileErrorText(failure), /已返回/);
    if (code !== "local_files.browse_location_changed") {
      assert.equal(failed.directory, null);
      assert.deepEqual(failed.navigationRoots, []);
      await controller.refresh();
      assert.equal(controller.snapshot(), failed, "refresh cannot invent a bookmark or change source");
    }
    assert.deepEqual(calls, ["open", "roots", "enter", "list:root:null"]);
    controller.dispose();
  }
});

test("leaving a slow directory opens fresh roots; old success and failure cannot alter the new page", async () => {
  for (const failure of [false, true]) {
    const old = deferred<LocalFileListPage>();
    const { controller, calls } = fixture({ list: () => old.promise });
    await controller.start();
    const entering = controller.enter(root);
    await Promise.resolve();
    assert.equal(controller.snapshot().phase, "directory");
    await controller.home();
    assert.equal(controller.snapshot().directory, null);
    assert.equal(controller.snapshot().phase, "idle");
    if (failure) old.reject(new Error("local_files.denied")); else old.resolve(page());
    await entering;
    assert.equal(controller.snapshot().error, null);
    assert.equal(controller.snapshot().directory, null);
    assert.equal(controller.snapshot().page, null);
    assert.ok(calls.includes("close:view-1:1"));
    controller.dispose();
  }
});

test("late generation-changing navigation releases its returned lease and does not touch new state", async () => {
  const late = deferred<LocalFileViewDirectory>();
  const { controller, calls } = fixture({ navigate: () => late.promise });
  await controller.start();
  await controller.enter(root);
  const navigating = controller.navigate(directory("child"));
  await controller.home();
  late.resolve({ view: { view_ref: "view-1", page_generation: 2 }, directory: directory("child") });
  await navigating;
  assert.equal(controller.snapshot().directory, null);
  assert.ok(calls.includes("close:view-1:2"));
  assert.equal(calls.filter(call => call === "list:child:null").length, 0);
  controller.dispose();
});

test("continuation reads are single-flight and append only the current revision", async () => {
  const next = deferred<LocalFileListPage>();
  let reads = 0;
  const { controller } = fixture({ list: async (_view, request) => {
    reads++;
    return request.cursor === null ? page("root", [directory("first")], "cursor") : next.promise;
  } });
  await controller.start();
  await controller.enter(root);
  assert.equal(reads, 1);
  const loading = controller.more();
  await controller.more();
  assert.equal(reads, 2);
  assert.equal(controller.snapshot().page?.entries[0]?.display_name, "first");
  next.resolve(page("root", [directory("second")]));
  await loading;
  assert.deepEqual(controller.snapshot().page?.entries.map(item => item.display_name), ["first", "second"]);
  await controller.more();
  assert.equal(reads, 2);
  controller.dispose();
});

test("changed page revision clears stale rows and cursor; refresh proves the retained bookmark", async () => {
  const { controller, calls } = fixture({ list: async (_view, request) => request.cursor === null ?
    page(request.directory_ref, [], "next") : { ...page(), revision: "changed" } });
  await controller.start();
  await controller.enter(root);
  await controller.more();
  assert.equal(controller.snapshot().page, null);
  assert.match(fileErrorText(controller.snapshot().error), /刷新当前目录/);
  await controller.refresh();
  assert.ok(calls.includes("refresh"));
  assert.equal(controller.snapshot().directory?.entry_ref, "fresh");
  assert.equal(controller.snapshot().error, null);
  controller.dispose();
});

test("missing List fails closed, failed navigation never appends a trail, and windows remain independent", async () => {
  let reads = 0;
  const blocked = fixture({ enter: async () => ({ ...directory(), allowed_actions: ["create_file"] }),
    list: async () => { reads++; return page(); } });
  const healthy = fixture({ navigate: async () => { throw new Error("local_files.unavailable"); } });
  await blocked.controller.start();
  await healthy.controller.start();
  await blocked.controller.enter(root);
  assert.equal(reads, 0);
  assert.equal(blocked.controller.snapshot().trail.length, 0);
  assert.match(fileErrorText(blocked.controller.snapshot().error), /权限/);
  await healthy.controller.enter(root);
  await healthy.controller.navigate(directory("child"));
  assert.equal(healthy.controller.snapshot().trail.length, 1);
  blocked.controller.dispose();
  await healthy.controller.refresh();
  assert.equal(healthy.controller.snapshot().error, null);
  healthy.controller.dispose();
});

test("close during open releases late display lease; React effect replay can open a fresh view", async () => {
  const late = deferred<{ view_ref: string; page_generation: number }>();
  let first = true;
  const { controller, calls } = fixture({ open: async () => {
    if (first) { first = false; return late.promise; }
    return { view_ref: "new-view", page_generation: 1 };
  } });
  const starting = controller.start();
  controller.dispose();
  await controller.start();
  late.resolve({ view_ref: "old-view", page_generation: 1 });
  await starting;
  assert.ok(calls.includes("close:old-view:1"));
  assert.equal(calls.filter(call => call === "roots").length, 1);
  controller.dispose();
  assert.ok(calls.includes("close:new-view:1"));
});

test("permission denial removes previously displayed metadata without interpreting it as proven revocation", async () => {
  const { controller } = fixture({ refresh: async () => { throw new DesktopRuntimeError("local_files.denied", "test"); } });
  await controller.start();
  await controller.enter(root);
  await controller.refresh();
  assert.equal(controller.snapshot().directory, null);
  assert.deepEqual(controller.snapshot().trail, []);
  assert.deepEqual(controller.snapshot().roots, []);
  assert.equal(controller.snapshot().page, null);
  assert.match(fileErrorText(controller.snapshot().error), /当前没有/);
  controller.dispose();
});

test("row window stays bounded and preserves directory extent; read and uncertain-write errors differ", () => {
  const window = fileRowWindow(10000, 360000);
  assert.ok(window.end - window.start <= 64);
  assert.equal(window.before + (window.end - window.start) * 36 + window.after, 360000);
  assert.deepEqual(fileRowWindow(0, 9000), { start: 0, end: 0, before: 0, after: 0 });
  assert.notEqual(fileErrorText("local_files.conflict"), fileErrorText("local_files.effect_uncertain"));
  assert.notEqual(fileErrorText("local_files.denied"), fileErrorText("local_files.storage_unavailable"));
});

test("list and grid preserve 20k extents with bounded DOM windows across viewport sizes", () => {
  for (const [width, height] of [[240, 320], [640, 600], [1800, 1800], [4000, 1800]]) {
    const grid = fileGridWindow(20_000, 15_000, width!, height!);
    const rows = Math.ceil(20_000 / grid.columns);
    assert.ok(grid.end - grid.start <= 192);
    assert.equal(grid.start % grid.columns, 0);
    assert.equal(grid.before + Math.ceil((grid.end - grid.start) / grid.columns) * 104 + grid.after, rows * 104);
    assert.ok(grid.end - grid.start >= Math.ceil(height! / 104) * grid.columns);
  }
  assert.equal(fileRowWindow(20_000, 500_000).end - fileRowWindow(20_000, 500_000).start, 64);
  assert.equal(fileGridWindow(0, 9000, 320, 400).end, 0);
  assert.ok(fileGridWindow(20_000, Number.MAX_SAFE_INTEGER, 640, 600).start < 20_000);
});

test("owner automatically enumerates only the entered 20k directory in finite 64-row batches after first display", async () => {
  const { controller, calls, reads, selectors } = pagedFixture(20_000);
  await controller.start();
  assert.deepEqual(calls, ["open", "roots"]);
  await controller.enter(root);
  assert.equal(controller.snapshot().page?.entries.length, 64);
  assert.equal(controller.snapshot().phase, "idle");
  assert.equal(controller.snapshot().enumerating, true);
  controller.select("display-0");
  assert.equal(controller.snapshot().selectedRef, "display-0", "first-batch selection remains available during background reads");
  await until(controller, () => !controller.snapshot().enumerating);
  assert.equal(controller.snapshot().page?.entries.length, 20_000);
  assert.equal(controller.snapshot().error, null);
  assert.equal(reads.length, Math.ceil(20_000 / 64));
  assert.equal(new Set(reads.map(read => read.directory)).size, 1);
  assert.ok(reads.every(read => read.count <= 64));
  assert.ok(selectors.flat().length <= 1, "selection qualifies only its object; enumeration never issues authority for 20k rows");
  assert.equal(calls.some(call => call.startsWith("navigate:") || /preview|download|read_body|cancel/.test(call)), false);
  controller.dispose();
});

test("visible and selected qualification is bounded, preserves display keys, and refreshes authority after five minutes", async () => {
  const { controller, entries, selectors } = pagedFixture(400);
  await controller.start();
  await controller.enter(root);
  await until(controller, () => !controller.snapshot().enumerating);
  assert.equal(controller.captureFile("display-0"), null, "a signed display selector is not a download capability");
  await controller.qualifyVisible(entries.slice(0, 192).map(entry => entry.entry_ref));
  controller.select("display-0");
  await controller.qualifyVisible(entries.slice(192, 384).map(entry => entry.entry_ref));
  assert.ok(selectors.every(batch => batch.length <= 64));
  assert.equal(controller.snapshot().page?.entries[0]?.entry_ref, "display-0");
  assert.equal(controller.snapshot().selectedRef, "display-0");
  assert.ok(controller.operationSnapshot().page!.entries.length <= 193);
  const first = controller.captureFile("display-0")!;
  assert.notEqual(first.entry.entry_ref, "display-0");
  assert.equal(controller.displayRef(first.entry), "display-0");
  const originalNow = Date.now;
  const now = originalNow();
  Date.now = () => now + 301_000;
  try {
    assert.equal(controller.captureFile("display-0"), null);
    const operation = await controller.qualifyForOperation("display-0");
    assert.ok(operation);
    assert.notEqual(operation.directory?.entry_ref, controller.snapshot().directory?.entry_ref);
    assert.equal(operation.page?.directory_ref, operation.directory?.entry_ref);
    const renewed = controller.captureFile("display-0")!;
    assert.notEqual(renewed.entry.entry_ref, first.entry.entry_ref);
    assert.equal(renewed.entry.display_selector, first.entry.display_selector);
    assert.equal(controller.snapshot().selectedRef, "display-0");
  } finally { Date.now = originalNow; controller.dispose(); }
});

test("a late qualification cannot poison a new directory or block that directory's fresh qualification", async () => {
  const old = deferred<LocalFileQualificationOutcome[]>();
  const started = deferred<void>();
  const display = displayFile(0);
  let first = true;
  const { controller } = fixture({ list: async (_view, request) => page(request.directory_ref, [display]),
    qualify: async () => {
      if (first) { first = false; started.resolve(); return old.promise; }
      return [qualified({ ...display, entry_ref: "new-authority", allowed_actions: ["download"] })];
    },
  });
  await controller.start();
  await controller.enter(root);
  const obsolete = controller.qualifyVisible([display.entry_ref]);
  await started.promise;
  await controller.home();
  await controller.enter(root);
  await controller.qualifyForOperation(display.entry_ref);
  assert.equal(controller.captureFile(display.entry_ref)?.entry.entry_ref, "new-authority");
  old.resolve([qualified({ ...display, entry_ref: "old-authority", allowed_actions: ["download"] })]);
  await obsolete;
  assert.equal(controller.captureFile(display.entry_ref)?.entry.entry_ref, "new-authority");
  assert.equal(controller.snapshot().error, null);
  controller.dispose();
});

test("paste refreshes the retained cut source's own view without replacing or releasing the original selection", async () => {
  for (const kind of ["file", "directory"] as const) {
  const clipboard = new LocalFilesCutReference();
  const parent: LocalFileEntryView = { ...directory(), display_selector: "parent-selector", allowed_actions: ["list", "move_rename"] };
  const file: LocalFileEntryView = { ...displayFile(0), kind, byte_length: kind === "file" ? 8 : null };
  const resolved: LocalFileRootView = { root_id: "root", security_generation: 1, label: "Disk", kind: "local_volume",
    availability: "available", entry_ref: null, supported_actions: ["list", "move_rename"] };
  const qualifications: Array<Readonly<{ view: unknown; selectors: ReadonlyArray<string> }>> = [];
  const { controller, calls } = fixture({ enter: async () => parent,
    list: async (view, request) => ({ ...page(request.directory_ref, view.view_ref === "fork-view" ? [] : [file]), resolved_root: resolved }),
    qualify: async (view, selectors) => {
      qualifications.push({ view: { ...view }, selectors: [...selectors] });
      return selectors.map<LocalFileQualificationOutcome>(selector => {
        const display = selector === parent.display_selector ? parent : file;
        return qualified({ ...display, entry_ref: `authority-${qualifications.length}-${selector}`,
          revision: display.kind === "directory" ? "actual-directory-version" : display.revision,
          allowed_actions: ["list", "move_rename"], mutation_actions: ["move_rename"] }, display.revision);
      });
    },
    fork: async () => ({ view: { view_ref: "fork-view", page_generation: 1 },
      directory: { ...parent, entry_ref: "fork-directory", display_selector: "fork-parent-selector" }, resolved_root: resolved }),
  }, clipboard);
  await controller.start();
  await controller.enter(root);
  assert.equal(await controller.cut(file.entry_ref), true);
  const original = clipboard.snapshot()!;
  assert.equal(original.directory.revision, "actual-directory-version");
  assert.deepEqual(original.displayObservations, [
    { selector: parent.display_selector, revision: parent.revision },
    { selector: file.display_selector, revision: file.revision },
  ]);
  const fresh = await controller.qualifyCutSource(original);
  const again = await controller.qualifyCutSource(fresh);
  assert.deepEqual(again.displayObservations, original.displayObservations);
  const { displayObservations: omittedObservations, ...withoutObservations } = original;
  assert.ok(omittedObservations);
  await assert.rejects(controller.qualifyCutSource(withoutObservations), /browse_binding_invalid/);
  await assert.rejects(controller.qualifyCutSource({ ...original,
    displayObservations: original.displayObservations!.map(row => ({ ...row, revision: "wrong" })) }), /browse_binding_invalid/);
  assert.deepEqual(qualifications.at(-1)?.view, original.view);
  assert.notEqual(fresh.entry.entry_ref, original.entry.entry_ref);
  assert.notEqual(fresh.directory.entry_ref, original.directory.entry_ref);
  assert.equal(fresh.release, original.release);
  assert.equal(clipboard.snapshot(), original);
  assert.equal(calls.some(call => call.startsWith("close:view-1")), false);
  controller.dispose();
  }
});

test("background cursor cycles and display caps stop without discarding verified rows or retrying", async () => {
  let reads = 0;
  const stalled = fixture({ list: async (_view, request) => {
    reads += 1;
    return page(request.directory_ref, [directory(`verified-${reads}`)], "same-cursor");
  } });
  await stalled.controller.start();
  await stalled.controller.enter(root);
  await until(stalled.controller, () => !stalled.controller.snapshot().enumerating);
  assert.equal(reads, 2);
  assert.deepEqual(stalled.controller.snapshot().page?.entries.map(entry => entry.entry_ref), ["verified-1"]);
  assert.equal(stalled.controller.snapshot().page?.next_cursor, null);
  assert.equal(stalled.controller.snapshot().error, null);
  assert.match(fileErrorText(stalled.controller.snapshot().enumerationIssue), /游标未前进/);
  stalled.controller.select("verified-1");
  assert.equal(stalled.controller.snapshot().selectedRef, "verified-1");
  await stalled.controller.more();
  assert.equal(reads, 2);
  stalled.controller.dispose();

  const capped = pagedFixture(65_537);
  await capped.controller.start();
  await capped.controller.enter(root);
  await until(capped.controller, () => !capped.controller.snapshot().enumerating);
  assert.equal(capped.controller.snapshot().page?.entries.length, 65_536);
  assert.equal(capped.reads.length, 1024);
  assert.equal(capped.controller.snapshot().error, null);
  assert.match(fileErrorText(capped.controller.snapshot().enumerationIssue), /安全限制/);
  await capped.controller.more();
  assert.equal(capped.reads.length, 1024);
  capped.controller.dispose();
});

test("close and a rapid directory switch discard an old background response without stopping accepted work", async () => {
  for (const close of [false, true]) {
    const old = deferred<LocalFileListPage>();
    const started = deferred<void>();
    const { controller, calls } = fixture({ list: async (_view, request) => {
      if (request.cursor !== null) { started.resolve(); return old.promise; }
      return page(request.directory_ref, [directory("child")], request.directory_ref === "root" ? "old-cursor" : null);
    } });
    await controller.start();
    await controller.enter(root);
    await started.promise;
    if (close) controller.dispose(); else await controller.navigate(directory("child"));
    const current = controller.snapshot();
    old.resolve(page("root", [directory("must-not-appear")]));
    await Promise.resolve();
    await Promise.resolve();
    assert.equal(controller.snapshot(), current);
    assert.equal(controller.snapshot().page?.entries.some(entry => entry.entry_ref === "must-not-appear"), false);
    assert.equal(calls.some(call => /cancel|effect|transfer/.test(call)), false);
    controller.dispose();
  }
});

test("shared browsing keeps explicit bounded continuation and never owner-style full prefetch", async () => {
  let reads = 0;
  const { controller } = fixture({ source: "remote", list: async (_view, request) => {
    reads += 1;
    return page(request.directory_ref, [directory(`member-${reads}`)], reads < 3 ? `cursor-${reads}` : null);
  } });
  await controller.start();
  await controller.enter(root);
  assert.equal(reads, 1);
  assert.equal(controller.snapshot().enumerating, false);
  await controller.more();
  assert.equal(reads, 2);
  assert.equal(controller.snapshot().page?.entries.length, 2);
  controller.dispose();
});

test("presentation is window-local, resets its scroll, and survives home without changing native leases", async () => {
  const first = fixture();
  const second = fixture();
  await first.controller.start();
  await second.controller.start();
  first.controller.setScrollTop(800);
  first.controller.setPresentation("grid");
  assert.equal(first.controller.snapshot().scrollTop, 0);
  assert.equal(second.controller.snapshot().presentation, "list");
  await first.controller.home();
  assert.equal(first.controller.snapshot().presentation, "grid");
  assert.equal(first.calls.some(call => /qualify|cancel/.test(call)), false);
  first.controller.dispose();
  second.controller.dispose();
});

test("an uncertain shortcut is checked with its original exact view, directory reference and operation key", async () => {
  const parent = { ...directory(), display_selector: "parent-selector" };
  let qualifications = 0;
  let effects = 0;
  let queries = 0;
  const submitted: unknown[] = [];
  const { controller } = fixture({ enter: async () => parent, list: async (_view, request) => page(request.directory_ref, []),
    qualify: async () => [qualified({ ...parent, entry_ref: `qualified-parent-${++qualifications}` })],
    saveShortcut: async (view, request) => {
      submitted.push({ view: { ...view }, request: { ...request } });
      effects += 1;
      throw new DesktopRuntimeError("local_files.effect_uncertain", "test");
    },
    lookupShortcut: async (view, request) => {
      queries += 1;
      submitted.push({ view: { ...view }, request: { ...request } });
      return queries === 1 ? null : { shortcut_id: "saved", display_name: request.display_name };
    },
  });
  await controller.start();
  await controller.enter(root);
  const firstAttempt = controller.saveShortcut("original-op", "Original");
  assert.equal(controller.saveShortcut("original-op", "Original"), firstAttempt, "admission coalesces the same in-flight operation synchronously");
  await assert.rejects(firstAttempt);
  await assert.rejects(controller.saveShortcut("original-op", "Original"));
  assert.deepEqual(controller.pendingShortcut(), { operationId: "original-op", displayName: "Original" });
  assert.equal(effects, 1, "a missing receipt never submits the original mutation again");
  await controller.saveShortcut("original-op", "Original");
  assert.equal(qualifications, 1, "Unknown checks never mint a new parent reference");
  assert.equal(effects, 1);
  assert.deepEqual(submitted[1], submitted[0]);
  assert.deepEqual(submitted[2], submitted[0]);
  assert.equal(controller.pendingShortcut(), null);
  await controller.saveShortcut("original-op", "Original");
  assert.equal(submitted.length, 3, "a known receipt is not submitted again");
  controller.dispose();
});

test("a known shortcut rejection permits a later independent save; missing lookup never resubmits Unknown", async () => {
  let saves = 0;
  const rejected = fixture({ saveShortcut: async () => {
    saves += 1;
    if (saves === 1) throw new DesktopRuntimeError("local_files.denied", "test");
    return { shortcut_id: "saved", display_name: "Documents" };
  } });
  await rejected.controller.start();
  await rejected.controller.enter(root);
  await assert.rejects(rejected.controller.saveShortcut("rejected-op", "Documents"));
  assert.equal(rejected.controller.pendingShortcut(), null);
  await rejected.controller.saveShortcut("independent-op", "Documents");
  assert.equal(saves, 2);
  rejected.controller.dispose();

  let unknownSaves = 0;
  const unknown = fixture({ saveShortcut: async () => {
    unknownSaves += 1;
    throw new DesktopRuntimeError("local_files.intake_uncertain", "test");
  } });
  await unknown.controller.start();
  await unknown.controller.enter(root);
  await assert.rejects(unknown.controller.saveShortcut("unknown-op", "Documents"));
  await assert.rejects(unknown.controller.saveShortcut("unknown-op", "Documents"), /shortcut_lookup_unavailable/);
  assert.equal(unknownSaves, 1);
  assert.deepEqual(unknown.controller.pendingShortcut(), { operationId: "unknown-op", displayName: "Documents" });
  unknown.controller.dispose();
});

test("source profile, access, unknown, and worker failures remain distinct and path-free", () => {
  const codes = ["source_unsupported", "source_unavailable", "unavailable", "worker_unavailable", "browse_location_changed"];
  const messages = codes.map(code => fileErrorText(`local_files.${code}`));
  assert.equal(new Set(messages).size, codes.length);
  assert.equal(fileErrorText("local_files.source_unavailable"), "网络目录暂时无法访问。");
  assert.match(fileErrorText("local_files.source_unsupported"), /身份条件尚不受支持/);
  assert.match(fileErrorText("local_files.worker_unavailable"), /工作进程/);
  for (const message of messages) assert.doesNotMatch(message, /断网|密码|凭证|\\\\|Z:/);
});

test("list-only network entries do not advertise filesystem mutation or transfer actions", () => {
  const parent: LocalFileEntryView = { ...directory("network"), allowed_actions: ["list"], mutation_actions: [] };
  const file: LocalFileEntryView = { ...parent, entry_ref: "network-file", kind: "file", allowed_actions: [], byte_length: 7 };
  const moves = { cut: false, paste: false, cancel: false };
  assert.deepEqual(fileCommands(parent, file, "native_owner", true, moves), []);
  assert.deepEqual(fileCommands(parent, file, "remote", true, moves), []);
});

test("selection is window-local, observes only displayed rows, and clears with a new directory generation", async () => {
  const first = fixture();
  const second = fixture();
  await first.controller.start();
  await second.controller.start();
  await first.controller.enter(root);
  await second.controller.enter(root);
  first.controller.select("unseen");
  assert.equal(first.controller.snapshot().selectedRef, null);
  first.controller.select("child");
  assert.equal(first.controller.snapshot().selectedRef, "child");
  assert.equal(second.controller.snapshot().selectedRef, null);
  await first.controller.refresh();
  assert.equal(first.controller.snapshot().selectedRef, null);
  assert.equal(second.controller.snapshot().directory?.entry_ref, "root");
  first.controller.dispose();
  second.controller.dispose();
});

test("native file launch captures the real current lease, never UI generation or an unseen reference", async () => {
  const file: LocalFileEntryView = { ...directory("selected"), kind: "file", byte_length: 7, allowed_actions: ["download"] };
  const { controller } = fixture({ list: async (_view, request) => page(request.directory_ref, [file, directory("child")]) });
  assert.equal(controller.captureFile("selected"), null);
  await controller.start();
  await controller.enter(root);
  const captured = controller.captureFile("selected");
  assert.deepEqual(captured?.view, { view_ref: "view-1", page_generation: 1 });
  assert.notEqual(captured?.view.page_generation, controller.snapshot().generation);
  assert.equal(captured?.entry.revision, "entry-r1");
  assert.equal(controller.captureFile("unseen"), null);
  assert.equal(controller.captureFile("child"), null);
  captured!.view.page_generation = 99;
  captured!.entry.allowed_actions.push("delete");
  assert.equal(controller.captureFile("selected")?.view.page_generation, 1);
  assert.deepEqual(controller.captureFile("selected")?.entry.allowed_actions, ["download"]);
  await controller.navigate(directory("child"));
  assert.deepEqual(controller.captureFile("selected")?.view, { view_ref: "view-1", page_generation: 2 });
  controller.dispose();
  assert.equal(controller.captureFile("selected"), null);
  const remote = fixture({ source: "remote", list: async (_view, request) => page(request.directory_ref, [file]) });
  await remote.controller.start();
  await remote.controller.enter(root);
  assert.equal(remote.controller.captureFile("selected"), null);
  remote.controller.dispose();
});
