import assert from "node:assert/strict";
import { test } from "node:test";
import type { NotebookCheckpoint, NotebookCommitResult, NotebookScopeToken, NotebookSourceOpenResult, NotebookSourceSaveReceipt } from "../../../../.tmp/yichen-contracts/index.js";
import { NotebookRepository, type NotebookNativePort } from "../../src/modules/notebook/repository.js";
import { readOfficeRecord, officeRecordForWrite, type OfficeRecord } from "../../src/modules/notebook/office-record.js";
import { NotebookOfficeSessions } from "../../src/modules/notebook/office-sessions.js";
import { NotebookOfficeSource } from "../../src/modules/notebook/office-source.js";
import { cloneNativeOfficeDocument, createOfficeSession, encodeNativeOfficeDocument, type NativeDeckDocument, type NativeOfficeDocument, type OfficeDocumentKind, type OfficeEditorHandle, type OfficeEditorOptions, type OfficeEditorState } from "../../src/tools/office/index.js";
import { newDocument } from "../../src/tools/document-core/document-model.js";
import { createNotebookSourceWriter, digestNotebookBytes, type NotebookSourcePort } from "../../src/platform/notebook-runtime.js";

const clone = structuredClone;
const date = "2026-10-27T00:00:00.000Z";
function deck(title = "Deck"): NativeDeckDocument {
  return { format: "yichen.office", formatVersion: 1, kind: "deck", id: crypto.randomUUID(), title, assets: [],
    engine: { id: "yichen.finite-deck", version: "1.0.0", snapshotVersion: 1 },
    model: { width: 1280, height: 720, pages: [{ id: "page-a", name: "Page", background: "#ffffff", notes: "", elements: [] }] } };
}
function fakeEditor(options: OfficeEditorOptions<OfficeDocumentKind>) {
  let document = cloneNativeOfficeDocument(options.document), generation = options.initialGeneration ?? 0;
  let saved = options.initialDirty ? -1 : generation, readOnly = options.readOnly ?? false, disposed = false, mounted = false;
  let presentation = options.presentation ?? "full";
  const listeners = new Set<(state: OfficeEditorState) => void>();
  const getState = (): OfficeEditorState => ({ generation, dirty: generation !== saved, readOnly: readOnly || presentation === "read", disposed, composing: false, canUndo: generation > 0, canRedo: false });
  const publish = () => { for (const listener of listeners) listener(getState()); };
  const handle: OfficeEditorHandle<OfficeDocumentKind> & { edit(title: string): void; mounted(): boolean } = {
    kind: document.kind, mount() { mounted = true; }, unmount() { mounted = false; }, read: () => clone(document),
    rename(title) { this.edit(title); }, flush: async () => ({ generation, document: clone(document) }), getState,
    subscribe(listener) { listeners.add(listener); return () => listeners.delete(listener); },
    setReadOnly(value) { if (readOnly !== value) { readOnly = value; publish(); } }, setPresentation(value) { presentation = value; publish(); },
    undo() {}, redo() {}, acknowledgeSaved(value) { if (value === generation) { saved = value; publish(); } },
    dispose() { disposed = true; publish(); },
    edit(title) { if (getState().readOnly) throw new Error("office.read_only"); document = { ...document, title }; generation++; publish(); },
    mounted: () => mounted,
  };
  return handle;
}

function backend() {
  let token: NotebookScopeToken = { owner_person_id: "a".repeat(64), workspace_id: "b".repeat(32), auth_epoch: "epoch-a" };
  const documents = new Map<string, OfficeRecord | ReturnType<typeof newDocument>>(), drafts = new Map<string, NotebookCheckpoint>();
  const operations = new Map<string, NotebookCommitResult>(), requests: { command: string; input: Record<string, unknown> }[] = [];
  let loseCommit = false, hideReceipts = false, wrongReceipt = false, commits = 0;
  const native: NotebookNativePort = { async invoke<T>(command: string, payload: unknown): Promise<T> {
    const input = clone(payload) as Record<string, unknown>; requests.push({ command, input });
    if (command === "notebook.inspect") return { scope_token: token, store_version: 3, max_document_bytes: 33_554_432 } as T;
    assert.deepEqual(input.scope_token, token);
    if (command === "notebook.list") return { documents: [...documents.values()].map((row) => ({ id: row.id, kind: row.kind ?? "paged", title: row.title, revision: row.revision, updated_at: row.updatedAt })), next_after_id: null } as T;
    if (command === "notebook.get") return clone(documents.get(String(input.document_id)) ?? null) as T;
    if (command === "notebook.checkpoint_get") return clone([...drafts.values()].filter((row) => row.instance_id === input.instance_id)) as T;
    if (command === "notebook.checkpoint_put") {
      const old = drafts.get(String(input.draft_id)); assert.equal(input.expected_checkpoint_revision, old?.revision ?? null);
      const row: NotebookCheckpoint = { instance_id: String(input.instance_id), draft_id: String(input.draft_id), document_id: String(input.document_id),
        document: clone(input.document), base_revision: input.base_revision as number | null, generation: Number(input.generation),
        revision: (old?.revision ?? 0) + 1, recovery_intent: clone(input.recovery_intent ?? null) as NotebookCheckpoint["recovery_intent"] };
      drafts.set(row.draft_id, row); return clone(row) as T;
    }
    if (command === "notebook.commit") {
      commits++;
      const current = documents.get(String(input.document_id));
      if ((current?.revision ?? null) !== input.expected_revision) throw { code: "notebook.revision_conflict", currentRevision: current?.revision ?? null };
      const written = readOfficeRecord(input.document, false), saved = { ...written, revision: (current?.revision ?? 0) + 1, updatedAt: date };
      documents.set(saved.id, saved);
      const result: NotebookCommitResult = { document: saved, receipt: { operation_id: String(input.operation_id), document_id: saved.id, revision: saved.revision, updated_at: saved.updatedAt } };
      operations.set(String(input.operation_id), result);
      const draft = drafts.get(String(input.draft_id));
      if (draft && draft.generation === input.draft_generation && draft.recovery_intent?.operation_id === input.operation_id) drafts.delete(draft.draft_id);
      if (loseCommit) { loseCommit = false; throw new TypeError("lost ack"); }
      return clone(result) as T;
    }
    if (command === "notebook.operation_get") {
      if (hideReceipts) return null as T;
      const value = clone(operations.get(String(input.operation_id)) ?? null);
      if (value && wrongReceipt) value.document = { ...(value.document as OfficeRecord), nativeDocument: deck("Wrong body") };
      return value as T;
    }
    if (command === "notebook.checkpoint_clear") {
      assert.ok(operations.has(String(input.operation_id)), "clear must refer to an actual verified receipt");
      const row = drafts.get(String(input.draft_id));
      const cleared = !!row && row.revision === input.expected_checkpoint_revision && row.generation <= Number(input.through_generation)
        && row.recovery_intent?.operation_id === input.operation_id;
      if (cleared) drafts.delete(row!.draft_id); return { cleared } as T;
    }
    if (command === "notebook.templates_list") return [] as T;
    throw new Error(command);
  } };
  return { native, documents, drafts, operations, requests, commits: () => commits,
    lose: () => { loseCommit = true; }, hide: (value: boolean) => { hideReceipts = value; }, wrong: (value: boolean) => { wrongReceipt = value; },
    reauth: () => { token = { ...token, auth_epoch: "epoch-b" }; } };
}

test("STORE3 and explicit kind routing keep Office outside the paged validator", async () => {
  const host = backend(), native = deck(), legacy = { ...newDocument("Paged"), revision: 1 };
  host.documents.set(native.id, { ...officeRecordForWrite(native, null), revision: 1, updatedAt: date }); host.documents.set(legacy.id, legacy);
  const repository = await NotebookRepository.open(host.native);
  assert.deepEqual((await repository.list()).map((row) => row.id), [legacy.id]);
  assert.deepEqual((await repository.office.list()).map((row) => row.id), [native.id]);
  await assert.rejects(repository.load(native.id), /office_document_requires_office_owner/);
  assert.equal((await repository.office.load(native.id))?.nativeDocument.id, native.id);
  const invalid: NotebookNativePort = { async invoke<T>() { return { scope_token: {}, store_version: 1, max_document_bytes: 33_554_432 } as T; } };
  await assert.rejects(NotebookRepository.open(invalid), /invalid_store_response/);
  for (const store_version of [2, 4]) {
    const mismatched: NotebookNativePort = { async invoke<T>() { return { scope_token: { owner_person_id: "a".repeat(64), workspace_id: "b".repeat(32), auth_epoch: "epoch-a" }, store_version, max_document_bytes: 33_554_432 } as T; } };
    await assert.rejects(NotebookRepository.open(mismatched), /invalid_store_response/);
  }
  assert.throws(() => readOfficeRecord({ ...officeRecordForWrite(native, null), unknownField: true }, false), /invalid_record/);
});

test("lost commit ACK uses the exact receipt and only confirmed op may clear its draft", async () => {
  const host = backend(), document = deck(), repository = await NotebookRepository.open(host.native);
  const bound = repository.office.bind({ instanceId: "instance-a", documentId: document.id });
  const editor = fakeEditor({ document, initialDirty: true });
  const session = createOfficeSession(editor, bound.port, null);
  host.lose(); const result = await session.save();
  assert.equal(result.status, "saved"); assert.equal(host.commits(), 1); assert.equal(editor.getState().dirty, false);
  const writes = host.requests.filter((call) => call.command === "notebook.commit");
  const clears = host.requests.filter((call) => call.command === "notebook.checkpoint_clear");
  assert.equal(clears[0]?.input.operation_id, writes[0]?.input.operation_id);
  assert.equal((writes[0]!.input.document as OfficeRecord).updatedAt, "");
  assert.equal((writes[0]!.input.document as OfficeRecord).revision, 0);
});

test("cold recovery keeps null base, frozen original intent and current scope without a second commit", async context => {
  const host = backend(), original = deck("Original request"), repository = await NotebookRepository.open(host.native);
  const bound = repository.office.bind({ instanceId: "cold", documentId: original.id, draftId: "draft-cold" });
  const editor = fakeEditor({ document: original, initialDirty: true });
  host.hide(true); host.lose(); assert.equal((await createOfficeSession(editor, bound.port, null).save()).status, "unknown");
  // The first save resolved unknown, so preserve its actual write-ahead intent for crash recovery.
  const firstPut = host.requests.find((call) => call.command === "notebook.checkpoint_put")!.input;
  const cold: NotebookCheckpoint = { instance_id: "cold", draft_id: "draft-cold", document_id: original.id, revision: 1, base_revision: null,
    generation: 0, document: clone(firstPut.document), recovery_intent: clone(firstPut.recovery_intent) as NotebookCheckpoint["recovery_intent"] };
  host.drafts.set(cold.draft_id, cold); host.hide(false); host.reauth();
  const nextRepository = await NotebookRepository.open(host.native), editors: ReturnType<typeof fakeEditor>[] = [];
  const manager = new NotebookOfficeSessions({ instanceId: "cold", repository: nextRepository.office, autosaveMs: 60_000,
    createEditor: async (options) => { const value = fakeEditor(options); editors.push(value); return value; }, onChange() {}, onSaved() {} });
  context.after(() => manager.retire()); await manager.recover(cold);
  assert.equal(manager.snapshot()?.revision, "1"); assert.equal(manager.snapshot()?.dirty, false); assert.equal(host.commits(), 1);
  const query = host.requests.filter((call) => call.command === "notebook.operation_get").at(-1)!;
  assert.equal((query.input.scope_token as NotebookScopeToken).auth_epoch, "epoch-b");
  assert.equal(manager.snapshot()?.saveStatus, "idle");
  assert.equal(editors[0]?.getState().generation, 0);
});

test("unverified commit body stays unknown and cannot clear a newer checkpoint", async () => {
  const host = backend(), original = deck(), repository = await NotebookRepository.open(host.native);
  const bound = repository.office.bind({ instanceId: "instance-a", documentId: original.id });
  const editor = fakeEditor({ document: original, initialDirty: true }), session = createOfficeSession(editor, bound.port, null);
  host.lose(); host.wrong(true);
  assert.equal((await session.save()).status, "unknown");
  assert.equal(host.requests.filter((call) => call.command === "notebook.checkpoint_clear").length, 0);
  assert.equal(editor.getState().dirty, true);
});

test("an older recovered receipt cannot erase a later draft or silently replace a newer catalog revision", async context => {
  const host = backend(), original = deck("Written earlier"), repository = await NotebookRepository.open(host.native);
  const saved = { ...officeRecordForWrite(original, null), revision: 1, updatedAt: date };
  const op = "old-confirmed-op", newerDraft = { ...original, title: "Unwritten newer draft" };
  host.operations.set(op, { document: saved, receipt: { operation_id: op, document_id: original.id, revision: 1, updated_at: date } });
  host.documents.set(original.id, { ...saved, title: "External newer", nativeDocument: { ...original, title: "External newer" }, revision: 2 });
  const draft: NotebookCheckpoint = { instance_id: "newer", draft_id: "retained", document_id: original.id, revision: 2, generation: 2,
    base_revision: null, document: officeRecordForWrite(newerDraft, null), recovery_intent: { version: 1, operation_id: op, document_id: original.id,
      expected_revision: null, document: officeRecordForWrite(original, null), draft_id: "retained", generation: 1 } };
  host.drafts.set(draft.draft_id, draft);
  const manager = new NotebookOfficeSessions({ instanceId: "newer", repository: repository.office, autosaveMs: 60_000,
    createEditor: async options => fakeEditor(options), onChange() {}, onSaved() {} });
  context.after(() => manager.retire()); await manager.recover(draft);
  assert.equal(manager.snapshot()?.saveStatus, "conflict"); assert.equal(manager.snapshot()?.title, "Unwritten newer draft");
  assert.equal(manager.snapshot()?.dirty, true); assert.equal(host.commits(), 0);
  assert.equal(host.drafts.get(draft.draft_id)?.generation, 2);
  assert.equal(host.drafts.get(draft.draft_id)?.recovery_intent, null, "confirmed old intent is stripped but the later draft is retained");
  await assert.rejects(manager.saveActive(), /recovery_conflict/);
});

test("retained views do not replace engines/history and readonly views may persist an accepted library draft", async context => {
  const host = backend(), original = deck(), repository = await NotebookRepository.open(host.native), editors: ReturnType<typeof fakeEditor>[] = [];
  const manager = new NotebookOfficeSessions({ instanceId: "views", repository: repository.office, autosaveMs: 60_000,
    createEditor: async options => { const editor = fakeEditor(options); editors.push(editor); return editor; }, onChange() {}, onSaved() {} });
  context.after(() => manager.retire()); await manager.add(original);
  manager.mount({} as HTMLElement, "full", false); editors[0]!.edit("Hot edit");
  const id = manager.snapshot()?.sessionId;
  manager.park(); assert.equal(editors[0]!.mounted(), false); assert.equal(manager.snapshot()?.dirty, true);
  manager.mount({} as HTMLElement, "read", true); assert.equal(editors[0]!.getState().readOnly, true);
  await manager.saveActive(); assert.equal(manager.snapshot()?.dirty, false); assert.equal(editors.length, 1); assert.equal(manager.snapshot()?.sessionId, id);
  assert.equal((await repository.office.load(original.id))?.title, "Hot edit");
  manager.retire(); assert.equal(editors[0]!.getState().disposed, true, "explicit clean owner termination releases the engine, unlike view parking");
});

function sourceBackend(initial: Uint8Array) {
  let bytes = initial.slice(), version = 1, pauseChunk = false, uncertain = false, commits = 0;
  const operations = new Map<string, { bytes: Uint8Array; digest: string; receipt: NotebookSourceSaveReceipt }>();
  const calls: { command: string; input: Record<string, unknown> }[] = [];
  const opened = async (session_id = "source-a"): Promise<NotebookSourceOpenResult> => ({ session_id, display_name: "Native.ycoffice", baseline: {
    version_id: `v${version}`, byte_length: bytes.length, sha256: await digestNotebookBytes(bytes) }, save_supported: true, save_unavailable_reason: null });
  const port: NotebookSourcePort = { async invoke<T>(command: string, payload: unknown): Promise<T> {
    const input = clone(payload) as Record<string, unknown>; calls.push({ command, input });
    if (command === "notebook.source_close") return { session_id: input.session_id, closed: true } as T;
    if (command === "notebook.source_save_begin") {
      assert.equal(input.expected_baseline_id, `v${version}`);
      const receipt: NotebookSourceSaveReceipt = { session_id: String(input.session_id), operation_id: String(input.operation_id), byte_length: Number(input.byte_length), accepted_bytes: 0,
        state: "staging", baseline: null, failure: null, recovery_required: false };
      operations.set(receipt.operation_id, { bytes: new Uint8Array(receipt.byte_length), digest: String(input.sha256), receipt }); return clone(receipt) as T;
    }
    const operation = operations.get(String(input.operation_id));
    if (!operation || operation.receipt.session_id !== input.session_id) throw { code: "notebook.source_not_found" };
    if (command === "notebook.source_save_chunk") {
      if (pauseChunk) { pauseChunk = false; throw new TypeError("paused before upload"); }
      operation.bytes.set(input.bytes as number[], Number(input.offset)); operation.receipt.accepted_bytes = Number(input.offset) + (input.bytes as number[]).length;
    } else if (command === "notebook.source_save_commit") {
      commits++; bytes = operation.bytes.slice(); version++;
      operation.receipt = { ...operation.receipt, state: "saved", baseline: { version_id: `v${version}`, byte_length: bytes.length, sha256: await digestNotebookBytes(bytes) } };
      if (uncertain) throw new TypeError("lost commit ack");
    } else if (command === "notebook.source_save_status") {
      if (uncertain) return { ...clone(operation.receipt), state: "effect_uncertain", baseline: null, recovery_required: true } as T;
    } else throw new Error(command);
    return clone(operation.receipt) as T;
  } };
  return { port, opened, calls, bytes: () => bytes, commits: () => commits, pause: () => { pauseChunk = true; }, unknown: (value: boolean) => { uncertain = value; } };
}

test("source writer query is readonly; known staging resumes same op and rejects changed bytes/op", async () => {
  const host = sourceBackend(new Uint8Array([1])), opened = await host.opened(), writer = createNotebookSourceWriter(host.port, opened), bytes = new Uint8Array([3, 4, 5]);
  host.pause(); await assert.rejects(writer.write(bytes, "v1", { operationId: "fixed-op" }), /paused/);
  const before = host.calls.length; assert.equal((await writer.queryStatus("fixed-op", { bytes, baselineId: "v1" })).state, "staging");
  assert.deepEqual(host.calls.slice(before).map((call) => call.command), ["notebook.source_save_status"]);
  await assert.rejects(writer.write(new Uint8Array([9]), "v1", { operationId: "fixed-op" }), /operation_conflict/);
  await assert.rejects(writer.write(bytes, "v1", { operationId: "different-op" }), /operation_conflict/);
  assert.equal((await writer.write(bytes, "v1", { operationId: "fixed-op" })).baselineId, "v2"); assert.equal(host.commits(), 1);
  assert.equal(host.calls.filter((call) => call.command === "notebook.source_save_begin").length, 1);
  const other = createNotebookSourceWriter(host.port, await host.opened("source-b"));
  await assert.rejects(other.queryStatus("fixed-op", { bytes, baselineId: "v1" }), (error: unknown) => (error as { code?: string }).code === "notebook.source_not_found");
});

test("Office original owner retains unknown immutable bytes, no checkpoint, no implicit exit save", async context => {
  const original = deck(), sourceBytes = encodeNativeOfficeDocument(original), host = sourceBackend(sourceBytes), opened = await host.opened();
  const repository = (await NotebookRepository.open(backend().native)).office, editors: ReturnType<typeof fakeEditor>[] = [];
  const source = new NotebookOfficeSource({ sourceId: "resource-source", displayName: opened.display_name, format: "native_office",
    detection: { format: "native_office", verified: true, container: "text", features: [], warnings: [] }, document: original, bytes: sourceBytes, opened,
    writer: createNotebookSourceWriter(host.port, opened), identity: repository.identity, readCurrent: async () => original });
  const manager = new NotebookOfficeSessions({ instanceId: "source", repository, autosaveMs: 60_000,
    createEditor: async options => { const editor = fakeEditor(options); editors.push(editor); return editor; }, onChange() {}, onSaved() {} });
  context.after(() => manager.retire()); await manager.addSource(source); manager.mount({} as HTMLElement, "full", false);
  editors[0]!.edit("Original edited"); await manager.prepareHandoff(); manager.park();
  await assert.rejects(manager.flushAll({ preserveOriginalSources: true }), /unsaved_original_source/); assert.equal(host.commits(), 0);
  manager.mount({} as HTMLElement, "full", false); host.unknown(true);
  await assert.rejects(manager.saveActive(), /source_effect_uncertain|office_save_uncertain/); assert.equal(host.commits(), 1);
  const op = manager.snapshot()?.pendingOperationId; assert.ok(op);
  editors[0]!.edit("Newer draft"); await assert.rejects(manager.saveActive(), /office_save_uncertain/);
  assert.equal(manager.snapshot()?.pendingOperationId, op); assert.equal(host.commits(), 1);
  host.unknown(false); await manager.saveActive(); assert.equal(host.commits(), 2);
  assert.equal(manager.snapshot()?.dirty, false); assert.equal(manager.snapshot()?.title, "Newer draft");
  assert.equal(host.calls.filter((call) => call.command === "notebook.source_save_begin").length, 2);
  await assert.rejects(source.owner.checkpoint({ document: original, generation: 0, baseRevision: "v1" }), /checkpoint_unsupported/);
});

test("a retired Office owner still reports its settled accepted save failure", async () => {
  const host = backend(), repository = await NotebookRepository.open(host.native), original = deck();
  const manager = new NotebookOfficeSessions({ instanceId: "retired", repository: repository.office, autosaveMs: 60_000,
    createEditor: async options => fakeEditor(options), onChange() {}, onSaved() {} });
  host.hide(true); host.lose(); await assert.rejects(manager.add(original), /office_save_uncertain/);
  manager.retire(); await assert.rejects(manager.waitForAcceptedSaves(), /office_save_uncertain/);
});
