import { useState } from "react";
import { createRoot } from "react-dom/client";
import { flushSync } from "react-dom";
import type { NotebookCheckpoint, NotebookCommitResult, NotebookSourceOpenResult, NotebookSourceSaveReceipt } from "../../../../.tmp/yichen-contracts/index.js";
import { NotebookView } from "../../src/modules/notebook/NotebookView.js";
import { configureNotebookRuntimePorts, getNotebookController, openNotebookSource, setNotebookProjectionHost } from "../../src/modules/notebook/instance-service.js";
import { newDocument } from "../../src/tools/document-core/document-model.js";
import type { NotebookDocument } from "../../src/tools/document-core/contracts.js";
import { officeRecordForWrite, type OfficeRecord } from "../../src/modules/notebook/office-record.js";
import { requireStandardTextEditorTool } from "../../src/tools/standard-tools/text-editor.js";
import { digestNotebookBytes } from "../../src/platform/notebook-runtime.js";
import { encodeNativeOfficeDocument } from "../../src/tools/office/index.js";
import type { DocumentEditor } from "../../src/tools/document-editor/index.js";
import "../../src/design/tokens.css";

// Test ports model native receipts. This fixture is never part of the product owner or bundle.
const documents = new Map<string, OfficeRecord | NotebookDocument>(), drafts = new Map<string, NotebookCheckpoint>(), receipts = new Map<string, NotebookCommitResult>();
const legacy = { ...newDocument("旧分页文档"), revision: 1 };
legacy.content.header = [{ value: "Canvas header", workerProbe: "header-preserved" }];
legacy.content.main = [
  { value: "Canvas heading initial", level: "first", titleId: "canvas-initial-title" }, { value: "\n" },
  { value: "旧分页正文保留 Worker body", groupIds: ["canvas-real-group"], workerProbe: "main-preserved" },
];
legacy.content.footer = [{ value: "Canvas footer", workerProbe: "footer-preserved" }];
documents.set(legacy.id, legacy);
const workbookTool = await requireStandardTextEditorTool().loadOfficeWorkbook();
const first = workbookTool.createWorkbookDocument({ title: "生产工作簿" });
documents.set(first.id, { ...officeRecordForWrite(first, null), revision: 1, updatedAt: new Date().toISOString() });
const deckTool = await requireStandardTextEditorTool().loadOfficeDeck(), deck = deckTool.createDeckDocument(undefined, "生产演示文稿");
documents.set(deck.id, { ...officeRecordForWrite(deck, null), revision: 1, updatedAt: new Date().toISOString() });
const files = new Map<string, { name: string; bytes: Uint8Array; version: number; writable: boolean }>();
const sources = new Map<string, { file: NonNullable<ReturnType<typeof files.get>>; baseline: string }>();
const sourceOps = new Map<string, { bytes: Uint8Array; expected: string; receipt: NotebookSourceSaveReceipt }>();
let sourceWrites = 0, exports = 0;
configureNotebookRuntimePorts({
  native: { async invoke<T>(command: string, payload: unknown): Promise<T> {
    const input = payload as Record<string, unknown>;
    if (command === "notebook.inspect") return { scope_token: { owner_person_id: "a".repeat(64), workspace_id: "b".repeat(32), auth_epoch: "browser-test" }, store_version: 2, max_document_bytes: 33_554_432 } as T;
    if (command === "notebook.list") return { documents: [...documents.values()].map(row => ({ id: row.id, title: row.title, kind: row.kind ?? "paged", revision: row.revision, updated_at: row.updatedAt })), next_after_id: null } as T;
    if (command === "notebook.get") return structuredClone(documents.get(String(input.document_id)) ?? null) as T;
    if (command === "notebook.templates_list") return [] as T;
    if (command === "notebook.checkpoint_get") return structuredClone([...drafts.values()].filter(row => row.instance_id === input.instance_id)) as T;
    if (command === "notebook.checkpoint_put") {
      const old = drafts.get(String(input.draft_id));
      if ((old?.revision ?? null) !== input.expected_checkpoint_revision) throw new Error("notebook.checkpoint_conflict");
      const row: NotebookCheckpoint = { instance_id: String(input.instance_id), draft_id: String(input.draft_id), document_id: String(input.document_id),
        document: structuredClone(input.document), generation: Number(input.generation), base_revision: input.base_revision as number | null,
        revision: (old?.revision ?? 0) + 1, recovery_intent: structuredClone(input.recovery_intent ?? null) as NotebookCheckpoint["recovery_intent"] };
      drafts.set(row.draft_id, row); return structuredClone(row) as T;
    }
    if (command === "notebook.commit") {
      const previous = receipts.get(String(input.operation_id)); if (previous) return structuredClone(previous) as T;
      const current = documents.get(String(input.document_id));
      if ((current?.revision ?? null) !== input.expected_revision) throw { code: "notebook.revision_conflict", currentRevision: current?.revision ?? null };
      const saved = { ...structuredClone(input.document as OfficeRecord | NotebookDocument), revision: (current?.revision ?? 0) + 1, updatedAt: new Date().toISOString() };
      documents.set(saved.id, saved);
      const result: NotebookCommitResult = { document: saved, receipt: { operation_id: String(input.operation_id), document_id: saved.id, revision: saved.revision, updated_at: saved.updatedAt } };
      receipts.set(result.receipt.operation_id, result);
      const cp = drafts.get(String(input.draft_id));
      if (cp && cp.generation === input.draft_generation && (!cp.recovery_intent || cp.recovery_intent.operation_id === input.operation_id)) drafts.delete(cp.draft_id);
      return structuredClone(result) as T;
    }
    if (command === "notebook.operation_get") return structuredClone(receipts.get(String(input.operation_id)) ?? null) as T;
    if (command === "notebook.checkpoint_clear") {
      if (!receipts.has(String(input.operation_id))) throw new Error("notebook.operation_unconfirmed");
      const cp = drafts.get(String(input.draft_id));
      const cleared = !!cp && cp.revision === input.expected_checkpoint_revision && cp.generation <= Number(input.through_generation) && cp.recovery_intent?.operation_id === input.operation_id;
      if (cleared) drafts.delete(cp!.draft_id); return { cleared } as T;
    }
    throw new Error(command);
  } },
  source: { async invoke<T>(command: string, payload: unknown): Promise<T> {
    const input = payload as Record<string, unknown>;
    if (command === "notebook.source_open") {
      const file = files.get(String(input.read_reference_id)); if (!file) throw new Error("source fixture missing");
      const sessionId = crypto.randomUUID(), baseline = `file-version-${file.version}`;
      sources.set(sessionId, { file, baseline });
      const value: NotebookSourceOpenResult = { session_id: sessionId, display_name: file.name,
        baseline: { version_id: baseline, byte_length: file.bytes.length, sha256: await digestNotebookBytes(file.bytes) },
        save_supported: file.writable && input.write_reference_id !== null, save_unavailable_reason: null };
      return value as T;
    }
    const session = sources.get(String(input.session_id)); if (!session) throw new Error("source fixture expired");
    if (command === "notebook.source_read") {
      const offset = Number(input.offset), bytes = session.file.bytes.slice(offset, offset + Number(input.max_bytes));
      return { session_id: input.session_id, baseline_id: session.baseline, offset, bytes: [...bytes], end_of_file: offset + bytes.length === session.file.bytes.length } as T;
    }
    if (command === "notebook.source_close") return { session_id: input.session_id, closed: true } as T;
    const key = `${String(input.session_id)}:${String(input.operation_id)}`;
    if (command === "notebook.source_save_begin") {
      if (input.expected_baseline_id !== `file-version-${session.file.version}`) throw { code: "notebook.source_changed" };
      const receipt: NotebookSourceSaveReceipt = { session_id: String(input.session_id), operation_id: String(input.operation_id), state: "staging",
        accepted_bytes: 0, byte_length: Number(input.byte_length), baseline: null, failure: null, recovery_required: false };
      sourceOps.set(key, { bytes: new Uint8Array(receipt.byte_length), receipt, expected: String(input.expected_baseline_id) }); return structuredClone(receipt) as T;
    }
    const operation = sourceOps.get(key); if (!operation) throw { code: "notebook.source_not_found" };
    if (command === "notebook.source_save_chunk") {
      operation.bytes.set(input.bytes as number[], Number(input.offset)); operation.receipt.accepted_bytes = Number(input.offset) + (input.bytes as number[]).length;
    } else if (command === "notebook.source_save_commit") {
      sourceWrites++; session.file.bytes = operation.bytes.slice(); session.file.version++;
      operation.receipt = { ...operation.receipt, state: "saved", baseline: { version_id: `file-version-${session.file.version}`, byte_length: operation.bytes.length, sha256: await digestNotebookBytes(operation.bytes) } };
    } else if (command !== "notebook.source_save_status") throw new Error(command);
    return structuredClone(operation.receipt) as T;
  } },
  exportBytes: async () => { exports++; return "cancelled"; }, chooseNativeImport: async () => null,
  chooseOriginalSource: async () => null, releaseOriginalSourceReferences: async () => {},
});
let instanceId = "office-production-browser", mode: "read" | "quick" | "full" = "full";
let update: (id: string, value: typeof mode, projection?: "window" | "full_page", mounted?: boolean) => void;
const frame = () => new Promise<void>(done => requestAnimationFrame(() => done()));
function Harness() {
  const [state, setState] = useState({ id: instanceId, mode, projection: "window" as "window" | "full_page", mounted: true });
  update = (id, value, projection = state.projection, mounted = true) => {
    instanceId = id; mode = value; flushSync(() => setState({ id, mode: value, projection, mounted }));
  };
  return state.mounted ? <NotebookView instanceId={state.id} presentation={state.mode} projection={state.projection} /> : null;
}
const controller = () => getNotebookController(instanceId);
function pagedEditor(): DocumentEditor {
  const book = controller(), snapshot = book.getSnapshot();
  if (!snapshot.doc || snapshot.doc.kind === "canvas") throw new Error("No paged Notebook view is active.");
  const flowId = book.getViewState<{ flowId?: string }>()?.flowId ?? "main";
  return book.retainResource<{ instance: DocumentEditor }>(`editor:${snapshot.documentSessionId}:${flowId}`, () => { throw new Error("No real paged editor is mounted."); }).instance;
}
async function workerResult<T>(operation: Promise<T>): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  try { return await Promise.race([operation, new Promise<never>((_, reject) => { timer = setTimeout(() => reject(new Error("Real Canvas worker did not respond within 15 seconds.")), 15_000); })]); }
  finally { if (timer !== undefined) clearTimeout(timer); }
}
async function pagedProbe() {
  const editor = pagedEditor();
  // Read-only test diagnostics of the actual mounted adapter's pinned SDK commands.
  const command = (editor as unknown as { engine: { command: {
    getWordCount(): Promise<number>; getGroupIds(): Promise<string[]>;
    getValue(options: { extraPickAttrs: string[] }): { data: unknown };
    getValueAsync(options: { extraPickAttrs: string[] }): Promise<{ data: unknown }>;
  } } }).engine.command;
  const outline = await workerResult(editor.outline()), wordCount = await workerResult(command.getWordCount());
  const groups = await workerResult(command.getGroupIds());
  const options = { extraPickAttrs: ["workerProbe"] };
  const asyncValue = await workerResult(command.getValueAsync(options)), syncValue = command.getValue(options);
  return { outline, wordCount, groups, asyncData: asyncValue.data, syncData: syncValue.data };
}
await controller().ready(); await controller().select(first.id);
createRoot(document.querySelector("#root")!).render(<Harness />);
setNotebookProjectionHost(async input => { update(input.instanceId, input.presentation ?? "read"); await frame(); });
Object.assign(window, { notebookOffice: {
  ids: { workbook: first.id, deck: deck.id, paged: legacy.id },
  snapshot: () => structuredClone(controller().getSnapshot()),
  read: () => controller().readOfficeSnapshot(),
  nativeBytes: async () => [...encodeNativeOfficeDocument(await controller().readOfficeSnapshot())],
  save: () => controller().flush(),
  select: async (id: string) => { await controller().select(id); await frame(); },
  setMode: async (value: typeof mode) => { await controller().prepareHandoff(); update(instanceId, value); await frame(); },
  transfer: async (projection: "window" | "full_page") => {
    await controller().prepareHandoff(); update(instanceId, mode, projection, false); await frame(); update(instanceId, mode, projection, true); await frame();
  },
  openSource: async (name: string, data: number[], writable = true) => {
    const ref = crypto.randomUUID(); files.set(ref, { name, bytes: new Uint8Array(data), version: 1, writable });
    const result = await openNotebookSource({ kind: "original_file", source_key: ref, display_name: name, read_reference_id: ref,
      write_reference_id: writable ? `write-${ref}` : null, presentation: "full" });
    await frame(); return result;
  },
  savedFile: () => { const source = controller().getSnapshot().source; return source ? [...files.get(source.sourceId)!.bytes] : null; },
  sourceWrites: () => sourceWrites,
  exportCount: () => exports,
  library: () => structuredClone([...documents.values()]),
  pagedProbe,
  updatePagedHeading: async () => {
    const editor = pagedEditor(); editor.format("selectAll");
    editor.insert([{ value: "Canvas heading updated", level: "first", titleId: "canvas-updated-title" }, { value: "\n" },
      { value: "旧分页正文保留 Updated body", groupIds: ["canvas-real-group"], workerProbe: "main-preserved" }]);
    await frame(); return pagedProbe();
  },
  destroyPagedAndReopen: async () => {
    const old = pagedEditor(), book = controller(), documentId = book.getSnapshot().doc!.id;
    await book.prepareHandoff(); await book.flush();
    update(instanceId, mode, "full_page", false); await frame(); old.dispose();
    let disposedError = ""; try { old.format("bold"); } catch (error) { disposedError = error instanceof Error ? error.message : String(error); }
    const nextId = `paged-reopen-${crypto.randomUUID()}`, next = getNotebookController(nextId);
    await next.ready(); await next.select(documentId); update(nextId, "full", "full_page", true); await frame();
    return { disposedError, distinctController: next !== book };
  },
  freshReopen: async () => { const id = controller().getSnapshot().office!.documentId; update(`reopen-${crypto.randomUUID()}`, "full"); await controller().ready(); await controller().select(id); await frame(); },
  openDraftOnly: async () => {
    const id = `draft-only-${crypto.randomUUID()}`, document = deckTool.createDeckDocument(undefined, "仅草稿的演示");
    documents.clear(); drafts.clear();
    drafts.set("only-draft", { instance_id: id, draft_id: "only-draft", document_id: document.id, revision: 1,
      base_revision: null, generation: 0, document: officeRecordForWrite(document, null), recovery_intent: null });
    await getNotebookController(id).ready(); update(id, "full"); await frame();
  },
} });
