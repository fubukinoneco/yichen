import assert from "node:assert/strict";
import { test } from "node:test";
import type {
  NotebookCheckpoint,
  NotebookInspectResult,
  NotebookScopeToken,
} from "../../../.tmp/yichen-contracts/index.js";
import { DesktopRuntimeError } from "../src/core/desktop-runtime-error.js";
import {
  configureNotebookRuntimePorts,
  getNotebookController,
  notebookOpenFailureMessage,
  restoreNotebookInstance,
  subscribeNotebookInstanceReopen,
} from "../src/modules/notebook/notebook-runtime.js";
import { createNotebookHostRuntime } from "../src/platform/notebook-runtime.js";
import { newDocument } from "../src/tools/document-core/document-model.js";

const trace = "notebook-reopen-test";
const library = { instanceId: "test-library", binding: { kind: "library" } } as const;
const codeOf = (error: unknown): unknown =>
  (error as { code?: unknown })?.code ?? (error as Error)?.message;
const deferred = <T>() => {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((pass, fail) => { resolve = pass; reject = fail; });
  return { promise, resolve, reject };
};

function configure(owner = "a") {
  const scope: NotebookScopeToken = {
    owner_person_id: owner.repeat(64), workspace_id: "b".repeat(32), auth_epoch: `test-${owner}`,
  };
  const response: NotebookInspectResult = { scope_token: scope, store_version: 3, max_document_bytes: 33_554_432 };
  const document = { ...newDocument("Previously saved"), revision: 1 };
  const checkpoint: NotebookCheckpoint = {
    instance_id: "test-library", draft_id: "preexisting-draft", document_id: document.id,
    revision: 1, base_revision: 1, generation: 2, document: { ...document, title: "Prior draft" }, recovery_intent: null,
  };
  const calls: string[] = [];
  let inspect = async () => response;
  let readTemplates: () => Promise<unknown> = async () => [];
  let catalogError: unknown;
  configureNotebookRuntimePorts({ ...createNotebookHostRuntime(), native: {
    async invoke<T>(command: string, payload: unknown): Promise<T> {
      calls.push(command);
      if (command === "notebook.inspect") {
        assert.deepEqual(payload, {});
        return await inspect() as T;
      }
      assert.deepEqual((payload as { scope_token: unknown }).scope_token, scope);
      switch (command) {
        case "notebook.list": {
          if (catalogError) throw catalogError;
          return { documents: [{ id: document.id, title: document.title, kind: "paged", revision: 1, updated_at: document.updatedAt }], next_after_id: null } as T;
        }
        case "notebook.get": return document as T;
        case "notebook.checkpoint_get": return (checkpoint.instance_id === (payload as { instance_id: string }).instance_id ? [checkpoint] : []) as T;
        case "notebook.templates_list": return await readTemplates() as T;
        default: throw new Error(`unexpected business command: ${command}`);
      }
    },
  } });
  return {
    calls, response, document, checkpoint,
    inspections: () => calls.filter(command => command === "notebook.inspect").length,
    setInspect: (next: () => Promise<NotebookInspectResult>) => { inspect = next; },
    setTemplates: (next: () => Promise<unknown>) => { readTemplates = next; },
    setCatalogError: (next: unknown) => { catalogError = next; },
  };
}

function restore(instanceId = "test-library") {
  return restoreNotebookInstance({ instanceId, binding: { kind: "library" } });
}
function reopen(instanceId = "test-library") {
  return restoreNotebookInstance({ instanceId, binding: { kind: "library" } }, { retryOpen: true });
}

for (const code of ["notebook.migration_space_insufficient", "notebook.migration_busy"]) {
  test(`explicit reopen shares one fresh inspect after ${code} without resetting drafts or replaying writes`, async () => {
    const host = configure();
    const failure = new DesktopRuntimeError(code, trace, { category: "dependency_unavailable", retryability: "manual", safe_params: {} });
    const original = getNotebookController("test-library");
    const first = deferred<NotebookInspectResult>();
    host.setInspect(() => first.promise);
    const attempts = [reopen(), reopen(), restore("another-instance")];
    const allFailed = Promise.all(attempts.map(attempt => assert.rejects(attempt, error => error === failure)));
    first.reject(failure);
    await allFailed;
    assert.equal(host.inspections(), 1);
    assert.equal(original.getSnapshot().saveState, "error");

    const second = deferred<NotebookInspectResult>();
    host.setInspect(() => second.promise);
    await assert.rejects(restore(), error => error === failure);
    await assert.rejects(getNotebookController("passive-after-failure").ready(), error => error === failure);
    assert.equal(host.inspections(), 1, "passive restores and business readiness cannot try again");
    const reopened = [reopen(), reopen(), reopen("another-instance")];
    second.resolve(host.response);
    const [book, simultaneous, another] = await Promise.all(reopened);
    assert.equal(host.inspections(), 2);
    assert.equal(book, original);
    assert.equal(simultaneous, original);
    assert.notEqual(another, original);
    assert.equal(book.getSnapshot().saveState, "saved");
    assert.equal(book.getSnapshot().error, "");
    assert.deepEqual(book.getSnapshot().recoveryDrafts, [host.checkpoint]);
    assert.equal(book.getSnapshot().doc?.title, "Previously saved");
    assert.equal(await reopen(), original);
    assert.equal(host.inspections(), 2, "successful reopen keeps the live session");
    assert.ok(host.calls.every(command => !/commit|checkpoint_put|checkpoint_clear|operation_get/.test(command)));
  });
}

test("explicit reopen cannot retry integrity, authorization, or native never rejections", async () => {
  for (const [code, category, retryability] of [
    ["notebook.migration_backup_conflict", "integrity", "never"],
    ["identity.authentication_required", "authentication", "after_condition"],
    ["notebook.scope_mismatch", "authorization", "never"],
    ["notebook.migration_busy", "integrity", "manual"],
    ["notebook.migration_busy", "dependency_unavailable", "never"],
    ["notebook.unknown_manual_error", "dependency_unavailable", "manual"],
  ] as const) {
    const host = configure();
    const failure = new DesktopRuntimeError(code, trace, { category, retryability, safe_params: {} });
    host.setInspect(async () => { throw failure; });
    await assert.rejects(restore(), error => error === failure);
    host.setInspect(async () => host.response);
    await assert.rejects(reopen(), error => error === failure);
    await assert.rejects(reopen("another-instance"), error => error === failure);
    assert.equal(host.inspections(), 1);
  }
});

test("startup catalog failure is not an inspect failure, and a new view can use the admitted repository", async () => {
  const host = configure();
  const failure = new DesktopRuntimeError("notebook.migration_busy", trace, { category: "dependency_unavailable", retryability: "manual", safe_params: {} });
  host.setCatalogError(failure);
  await assert.rejects(restore(), error => error === failure);
  host.setCatalogError(null);
  await assert.rejects(reopen(), error => error === failure);
  assert.equal((await reopen("new-view")).getSnapshot().doc?.id, host.document.id);
  assert.equal(host.inspections(), 1);
});

test("late success and late failure from an old scope cannot join or poison the successor", async () => {
  for (const outcome of ["success", "failure"]) {
    const old = configure("a");
    const barrier = deferred<void>();
    const pending = deferred<NotebookInspectResult>();
    old.setInspect(() => { barrier.resolve(); return pending.promise; });
    const oldController = getNotebookController("test-library");
    const stale = assert.rejects(reopen(), error => codeOf(error) === "notebook.scope_changed");
    await barrier.promise;
    const next = configure("c");
    const fresh = await reopen();
    assert.notEqual(fresh, oldController);
    assert.ok(oldController.getSnapshot().retired);
    if (outcome === "success") pending.resolve(old.response);
    else pending.reject(new DesktopRuntimeError("notebook.migration_busy", trace));
    await stale;
    assert.deepEqual(old.calls, ["notebook.inspect"]);
    assert.equal(await restore(), fresh);
    assert.equal(next.inspections(), 1);
  }
});

test("a failed mounted projection can observe only its exact explicit reopen, without starting another inspect", async () => {
  const host = configure();
  const failure = new DesktopRuntimeError("notebook.migration_busy", trace);
  host.setInspect(async () => { throw failure; });
  await assert.rejects(restore(), error => error === failure);
  const controller = getNotebookController(library.instanceId);
  const opened: (typeof controller)[] = [];
  const failures: unknown[] = [];
  const stop = subscribeNotebookInstanceReopen(library, {
    ready: restored => opened.push(restored), failed: error => failures.push(error),
  });
  const unrelated = {
    ready: () => assert.fail("an unrelated projection cannot follow the library reopen"),
    failed: () => assert.fail("an unrelated projection cannot follow the library reopen"),
  };
  const stopOtherBinding = subscribeNotebookInstanceReopen(
    { ...library, binding: { kind: "document", documentId: host.document.id } },
    unrelated,
  );
  const stopOtherInstance = subscribeNotebookInstanceReopen(
    { ...library, instanceId: getNotebookController("other-mounted").instanceId },
    unrelated,
  );
  subscribeNotebookInstanceReopen(library, unrelated)();
  try {
    await assert.rejects(restore(), error => error === failure);
    assert.equal(host.inspections(), 1);
    assert.deepEqual(opened, []);
    assert.deepEqual(failures, []);

    await assert.rejects(reopen(), error => error === failure);
    assert.equal(host.inspections(), 2, "no background retry while busy");
    assert.deepEqual(failures, [failure]);

    host.setInspect(async () => host.response);
    const enteredTemplates = deferred<void>();
    const templates = deferred<unknown>();
    host.setTemplates(() => { enteredTemplates.resolve(); return templates.promise; });
    const opening = reopen();
    await enteredTemplates.promise;
    controller.restoreCurrentBinding();
    assert.deepEqual(controller.currentBinding, { kind: "document", documentId: host.document.id });
    templates.resolve([]);
    assert.equal(await opening, controller);
    assert.deepEqual(opened, [], "startup has not yet adopted the explicit library binding");
    controller.showLibrary();
    assert.deepEqual(opened, [controller]);
    assert.equal(await reopen(), controller);
    assert.deepEqual(opened, [controller]);
    assert.equal(host.inspections(), 3);
  } finally {
    stop();
    stopOtherBinding();
    stopOtherInstance();
  }
});

test("switching scope while a mounted projection follows a reopen suppresses its old callbacks", async () => {
  const old = configure();
  const busy = new DesktopRuntimeError("notebook.migration_busy", trace);
  old.setInspect(async () => { throw busy; });
  await assert.rejects(restore(), error => error === busy);
  const barrier = deferred<void>();
  const waiting = deferred<NotebookInspectResult>();
  old.setInspect(() => { barrier.resolve(); return waiting.promise; });
  const opened: unknown[] = [];
  const failed: unknown[] = [];
  const stop = subscribeNotebookInstanceReopen(library, {
    ready: restored => opened.push(restored), failed: error => failed.push(error),
  });
  try {
    const oldCaller = assert.rejects(reopen(), error => codeOf(error) === "notebook.scope_changed");
    await barrier.promise;
    const next = configure("c");
    const newController = await reopen();
    waiting.resolve(old.response);
    await oldCaller;
    assert.deepEqual(opened, []);
    assert.deepEqual(failed, []);
    assert.equal(await restore(), newController);
    assert.deepEqual(old.calls, ["notebook.inspect", "notebook.inspect"]);
    assert.equal(next.inspections(), 1);
  } finally {
    stop();
  }
});

test("reopening an old layout cannot reauthorize its missing source session", async () => {
  const host = configure();
  await assert.rejects(
    restoreNotebookInstance({
      instanceId: "cold-source", binding: { kind: "source", sourceId: "retired-ticket" },
    }, { retryOpen: true }),
    error => codeOf(error) === "notebook.source_authorization_required",
  );
  assert.equal(host.inspections(), 1);
  assert.equal(getNotebookController("cold-source").getSnapshot().source, null);
});

test("notebook open failure text classifies known migration outcomes without exposing raw details", () => {
  const privatePath = "C:\\private\\notebook.sqlite3";
  function describe(code: string) {
    return notebookOpenFailureMessage(Object.assign(new Error(privatePath), { code }));
  }
  const space = describe("notebook.migration_space_insufficient");
  const busy = describe("notebook.migration_busy");
  const conflict = describe("notebook.migration_backup_conflict");
  const unknown = describe("notebook.unclassified");
  assert.match(space, /释放空间后重新打开/);
  assert.match(busy, /等待当前操作结束后重新打开/);
  assert.match(conflict, /升级已停止.*不要手动移动或删除/);
  assert.doesNotMatch(conflict, /授权|重新打开/);
  assert.equal(unknown, "笔记本未能打开。");
  for (const message of [space, busy, conflict, unknown]) assert.ok(!message.includes(privatePath));
});
