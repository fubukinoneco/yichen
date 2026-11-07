import assert from "node:assert/strict";
import { test } from "node:test";
import type { NotebookDocument } from "../src/tools/document-core/contracts.js";
import { newDocument } from "../src/tools/document-core/document-model.js";
import { openOriginalDocumentSession } from "../src/tools/document-capabilities/original-document-session.js";
import {
  configureNotebookRuntimePorts, flushNotebookRuntime, getNotebookController, resetNotebookRuntimeScope,
} from "../src/modules/notebook/instance-service.js";
import type { NotebookHostRuntime } from "../src/platform/notebook-runtime.js";

function deferred() {
  let resolve!: () => void;
  const promise = new Promise<void>(done => { resolve = done; });
  return { promise, resolve };
}

function fixture() {
  let document: NotebookDocument = { ...newDocument("Before exit"), revision: 1 };
  let failCheckpoint = false;
  let beforeCommit: (() => Promise<void>) | null = null;
  const events: string[] = [];
  const runtime: NotebookHostRuntime = {
    native: { async invoke<T>(command: string, payload: unknown) {
      const input = payload as Record<string, unknown>;
      if (command === "notebook.inspect") return { scope_token: { owner_person_id: "a".repeat(64), workspace_id: "b".repeat(32), auth_epoch: "epoch" }, store_version: 2, max_document_bytes: 32 * 1024 * 1024 } as T;
      if (command === "notebook.list") return { documents: [{ id: document.id, title: document.title, kind: document.kind ?? 'paged', updated_at: document.updatedAt, revision: document.revision }], next_after_id: null } as T;
      if (command === "notebook.get") return structuredClone(document) as T;
      if (command === "notebook.templates_list" || command === "notebook.checkpoint_get") return [] as T;
      if (command === "notebook.checkpoint_put") {
        events.push("checkpoint");
        if (failCheckpoint) throw new Error("notebook.disk_full");
        return { ...input, revision: 1 } as T;
      }
      if (command === "notebook.commit") {
        events.push("commit");
        await beforeCommit?.();
        assert.equal(input.expected_revision, document.revision);
        document = { ...structuredClone(input.document as NotebookDocument), revision: document.revision + 1 };
        return { document, receipt: { operation_id: input.operation_id, document_id: document.id, revision: document.revision, updated_at: document.updatedAt } } as T;
      }
      throw new Error(`Unexpected command ${command}`);
    } },
    source: { async invoke() { throw new Error("No file access in exit fixture"); } },
    exportBytes: async () => "cancelled", chooseNativeImport: async () => null,
    chooseOriginalSource: async () => null, releaseOriginalSourceReferences: async () => {},
  };
  return { runtime, events, document: () => document, fail: (value: boolean) => { failCheckpoint = value; }, gate: (value: (() => Promise<void>) | null) => { beforeCommit = value; } };
}

test("exit flush awaits pending editor handoff and durable commit, rejecting writes during the gate", async () => {
  const host = fixture();
  configureNotebookRuntimePorts(host.runtime);
  const book = getNotebookController("exit-pending");
  try {
    await book.ready();
    const lease = book.attachProjection({ projectionId: "exit-window", readOnly: false });
    const entered = deferred(), release = deferred(), committed = deferred(), commitRelease = deferred();
    book.registerHandoffGuard("pending-input", async () => {
      entered.resolve(); await release.promise;
      book.mutate(draft => { draft.title = "Pending IME result"; });
    });
    host.gate(async () => { committed.resolve(); await commitRelease.promise; });
    let settled = false;
    const exiting = flushNotebookRuntime().finally(() => { settled = true; });
    await entered.promise;
    assert.equal(settled, false); assert.deepEqual(host.events, []);
    release.resolve(); await committed.promise;
    assert.throws(() => book.mutate(draft => { draft.title = "Late input"; }), /runtime_flush_in_progress/);
    await assert.rejects(book.flush(), /runtime_flush_in_progress/);
    assert.equal(lease.isCurrent(), false);
    assert.equal(settled, false);
    commitRelease.resolve(); await exiting;
    assert.deepEqual(host.events, ["checkpoint", "commit"]);
    assert.equal(host.document().title, "Pending IME result");
    assert.equal(book.getSnapshot().saveState, "saved");
    assert.equal(lease.isCurrent(), true);
  } finally { resetNotebookRuntimeScope("exit-pending-done"); }
});

test("exit flush failure blocks the caller, retains the draft, and allows a successful retry", async () => {
  const host = fixture();
  configureNotebookRuntimePorts(host.runtime);
  const book = getNotebookController("exit-failure");
  try {
    await book.ready(); book.mutate(draft => { draft.title = "Keep this draft"; });
    host.fail(true);
    await assert.rejects(flushNotebookRuntime(), /notebook.disk_full/);
    assert.equal(host.document().title, "Before exit");
    assert.equal(book.getSnapshot().doc?.title, "Keep this draft");
    assert.equal(book.getSnapshot().saveState, "error");
    host.fail(false); await flushNotebookRuntime();
    assert.equal(host.document().title, "Keep this draft");
  } finally { resetNotebookRuntimeScope("exit-failure-done"); }
});

test("exit never saves a dirty original file and awaits an explicitly accepted source save", async () => {
  const host = fixture(); configureNotebookRuntimePorts(host.runtime);
  const book = getNotebookController("exit-source");
  const entered = deferred(), release = deferred();
  let writes = 0;
  const source = await openOriginalDocumentSession({
    source: { sourceId: "exit-source", displayName: "original.txt", baselineId: "b1", writeSupported: true },
    bytes: new TextEncoder().encode("original"),
    write: async () => { writes++; entered.resolve(); await release.promise; return { baselineId: "b2" }; },
  });
  try {
    await book.ready(); await book.setSource({ kind: "original_file", sourceId: "exit-source", displayName: "original.txt" }, source);
    await source.setPresentation("full"); source.replaceText("unsaved original edit");
    await assert.rejects(flushNotebookRuntime(), /unsaved_original_source/);
    assert.equal(writes, 0);
    const saving = source.save(); await entered.promise;
    resetNotebookRuntimeScope("retired-source-with-accepted-save");
    let settled = false;
    const exiting = flushNotebookRuntime().finally(() => { settled = true; });
    await Promise.resolve(); await Promise.resolve(); assert.equal(settled, false);
    release.resolve(); await saving; await exiting;
    assert.equal(writes, 1); assert.equal(source.getSnapshot().dirty, false);
  } finally { release.resolve(); await source.dispose(); resetNotebookRuntimeScope("exit-source-done"); }
});

test("a retired owner's settled source-save failure is not hidden by a cleared saving flag", async () => {
  const host = fixture(); configureNotebookRuntimePorts(host.runtime);
  const book = getNotebookController("exit-retired-failure");
  const source = await openOriginalDocumentSession({
    source: { sourceId: "failed-source", displayName: "original.txt", baselineId: "b1", writeSupported: true },
    bytes: new TextEncoder().encode("original"), write: async () => { throw new Error("notebook.source_io_failure"); },
  });
  try {
    await book.ready(); await book.setSource({ kind: "original_file", sourceId: "failed-source", displayName: "original.txt" }, source);
    await source.setPresentation("full"); source.replaceText("retained draft");
    await assert.rejects(source.save(), /source_io_failure/);
    assert.equal(source.getSnapshot().saving, false);
    resetNotebookRuntimeScope("retired-failed-owner");
    await assert.rejects(flushNotebookRuntime(), /source_io_failure/);
    assert.equal(source.getSnapshot().dirty, true);
  } finally { await source.dispose(); resetNotebookRuntimeScope("exit-retired-failure-done"); }
});
