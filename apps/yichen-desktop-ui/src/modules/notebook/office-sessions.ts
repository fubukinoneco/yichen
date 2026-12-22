import {
  copyNativeOfficeDocument, createOfficeSession, type NativeOfficeDocument,
  type OfficeDocumentKind, type OfficeEditorFactory, type OfficeEditorHandle, type OfficeEditorPresentation, type OfficeEditorState,
  type OfficeConversionLoss,
} from "../../tools/office/index.js";
import type { NotebookCheckpoint } from "../../../../../.tmp/yichen-contracts/index.js";
import { officeSummary, readOfficeRecord, type OfficeRecord, type OfficeSummary } from "./office-record.js";
import type { NotebookOfficeRepositoryPort } from "./office-repository.js";
import type { NotebookOfficeSource } from "./office-source.js";
import type { DocumentCapabilities } from "../../tools/document-capabilities/document-capabilities.js";

export interface NotebookOfficeViewState {
  documentId: string;
  sessionId: string;
  kind: OfficeDocumentKind;
  title: string;
  revision: string | null;
  dirty: boolean;
  composing: boolean;
  canUndo: boolean;
  canRedo: boolean;
  saveStatus: "idle" | "saving" | "conflict" | "uncertain" | "failed";
  pendingOperationId: string | null;
  error: string | null;
  preparing: boolean;
  source: { sourceId: string; displayName: string; format: "native_office" | "xlsx" | "pptx"; capabilities: DocumentCapabilities; warnings: readonly string[]; losses: readonly OfficeConversionLoss[]; writeAuthorized: boolean } | null;
}

type OfficeSession = ReturnType<typeof createOfficeSession<OfficeDocumentKind>>;
type OfficeEntry = {
  id: string;
  sessionId: string;
  title: string;
  editor: OfficeEditorHandle<OfficeDocumentKind>;
  session: OfficeSession;
  saving: Promise<void> | null;
  saveTail: Promise<void> | null;
  timer: ReturnType<typeof setTimeout> | null;
  unsubscribers: (() => void)[];
  conflict: boolean;
  knownRevision: number | null;
  source: NotebookOfficeSource | null;
  viewReadOnly: boolean;
  presentation: OfficeEditorPresentation;
  preparing: boolean;
  error: string | null;
};

export class NotebookOfficeSessions {
  private readonly entries = new Map<string, OfficeEntry>();
  private activeId: string | null = null;
  private retired = false;

  constructor(private readonly options: {
    instanceId: string;
    repository: NotebookOfficeRepositoryPort;
    autosaveMs: number;
    createEditor?: OfficeEditorFactory<OfficeDocumentKind>;
    onChange(): void;
    onSaved(summary: OfficeSummary): void;
  }) {}

  has(id: string): boolean { return this.entries.has(`library:${id}`); }
  hasSource(id: string): boolean { return this.entries.has(`source:${id}`); }
  activeDocumentId(): string | null { return this.active()?.id ?? null; }
  private active(): OfficeEntry | null { return this.activeId ? this.entries.get(this.activeId) ?? null : null; }
  private assertActive(): OfficeEntry {
    if (this.retired) throw new Error("notebook.scope_changed");
    const entry = this.active(); if (!entry) throw new Error("notebook.office_document_not_open"); return entry;
  }

  snapshot(): NotebookOfficeViewState | null {
    const entry = this.active(); if (!entry) return null;
    const state = entry.editor.getState(), session = entry.session.getState();
    return { documentId: entry.id, sessionId: entry.sessionId, kind: entry.editor.kind, title: entry.title,
      revision: session.revision, dirty: state.dirty, composing: state.composing, preparing: entry.preparing,
      canUndo: state.canUndo && !entry.conflict && session.status !== "conflict", canRedo: state.canRedo && !entry.conflict && session.status !== "conflict",
      saveStatus: entry.conflict ? "conflict" : session.status, pendingOperationId: session.pendingOperationId,
      error: entry.conflict ? "notebook.recovery_conflict" : entry.error ?? session.error,
      source: entry.source ? { sourceId: entry.source.sourceId, displayName: entry.source.displayName, format: entry.source.format,
        capabilities: entry.source.capabilities(), warnings: entry.source.warnings, losses: entry.source.importLosses,
        writeAuthorized: entry.source.originalWriteAuthorized } : null };
  }

  private async createEntry(document: NativeOfficeDocument, record: OfficeRecord | null, recovery?: NotebookCheckpoint): Promise<OfficeEntry> {
    if (this.retired) throw new Error("notebook.scope_changed");
    const initial = { initialGeneration: recovery?.generation ?? 0, initialDirty: !!recovery || !record };
    const editor = this.options.createEditor ? await this.options.createEditor({ document, ...initial }) : await (async () => {
      const tool = (await import("../../tools/standard-tools/text-editor.js")).requireStandardTextEditorTool();
      return document.kind === "workbook"
        ? (await tool.loadOfficeWorkbook()).createWorkbookEditor({ document, ...initial })
        : (await tool.loadOfficeDeck()).createDeckEditor({ document, ...initial });
    })();
    if (this.retired) { editor.dispose(); throw new Error("notebook.scope_changed"); }
    let entry: OfficeEntry;
    try {
      const binding = this.options.repository.bind({ instanceId: this.options.instanceId, documentId: document.id,
        ...(recovery ? { draftId: recovery.draft_id } : {}), onSaved: (saved) => {
          entry.knownRevision = Math.max(entry.knownRevision ?? 0, saved.revision); this.options.onSaved(officeSummary(saved));
        } });
      const checkpoint = recovery ? await binding.port.loadCheckpoint(document.id) : null;
      if (recovery && !checkpoint) throw new Error("notebook.office_recovery_draft_missing");
      const session = createOfficeSession(editor, binding.port,
        checkpoint ? checkpoint.baseRevision : record ? String(record.revision) : null, {
          ...(checkpoint ? { checkpoint } : {}), canSave: () => !this.retired,
        });
      entry = { id: document.id, sessionId: `notebook-office-session-${crypto.randomUUID()}`, title: document.title,
        editor, session, saving: null, saveTail: null, timer: null, unsubscribers: [], conflict: false, knownRevision: record?.revision ?? null,
        source: null, viewReadOnly: false, presentation: "full", preparing: false, error: null };
      entry.unsubscribers.push(editor.subscribe((state) => this.editorChanged(entry, state)), session.subscribe(() => this.options.onChange()));
      if (checkpoint?.pendingSave) await session.recoverPending();
      if (checkpoint && session.getState().status !== "uncertain" && session.getState().status !== "conflict") {
        entry.conflict = session.getState().revision !== (entry.knownRevision === null ? null : String(entry.knownRevision));
      }
      return entry;
    } catch (error) { editor.dispose(); throw error; }
  }

  private editorChanged(entry: OfficeEntry, state: OfficeEditorState): void {
    entry.title = entry.editor.read().title;
    this.options.onChange();
    if (entry.source || this.retired || !state.dirty || entry.conflict || entry.session.getState().status === "conflict") return;
    if (entry.timer) clearTimeout(entry.timer);
    entry.timer = setTimeout(() => {
      entry.timer = null; void this.saveEntry(entry).catch(() => {});
    }, this.options.autosaveMs);
  }

  async open(id: string): Promise<void> {
    if (this.retired) throw new Error("notebook.scope_changed");
    const key = `library:${id}`;
    let entry = this.entries.get(key);
    if (!entry) {
      const record = await this.options.repository.load(id);
      if (!record) throw new Error("notebook.document_not_found");
      this.options.onSaved(officeSummary(record));
      entry = await this.createEntry(record.nativeDocument, record);
    }
    try { await this.prepareHandoff(); }
    catch (error) { if (!this.entries.has(key)) this.disposeEntry(entry); throw error; }
    this.active()?.editor.unmount(); this.entries.set(key, entry); this.activeId = key; this.options.onChange();
  }

  async create(kind: OfficeDocumentKind, title: string): Promise<void> {
    const tool = (await import("../../tools/standard-tools/text-editor.js")).requireStandardTextEditorTool();
    const document = kind === "workbook"
      ? (await tool.loadOfficeWorkbook()).createWorkbookDocument({ title })
      : (await tool.loadOfficeDeck()).createDeckDocument(undefined, title);
    return this.add(document);
  }

  async add(document: NativeOfficeDocument): Promise<void> {
    if (this.has(document.id)) throw new Error("notebook.office_document_already_open");
    const entry = await this.createEntry(document, null);
    try { await this.prepareHandoff(); }
    catch (error) { this.disposeEntry(entry); throw error; }
    this.active()?.editor.unmount(); this.entries.set(`library:${entry.id}`, entry); this.activeId = `library:${entry.id}`; this.options.onChange();
    await this.saveEntry(entry);
  }

  async recover(draft: NotebookCheckpoint): Promise<void> {
    const key = `library:${draft.document_id}`, old = this.entries.get(key);
    if (old?.saving) await old.saving;
    if (old?.editor.getState().dirty) throw new Error("notebook.office_live_draft_requires_save");
    const document = readOfficeRecord(draft.document, false).nativeDocument;
    const record = await this.options.repository.load(draft.document_id);
    const entry = await this.createEntry(document, record, draft);
    try { await this.prepareHandoff(); }
    catch (error) { this.disposeEntry(entry); throw error; }
    this.active()?.editor.unmount(); if (old) this.disposeEntry(old);
    this.entries.set(key, entry); this.activeId = key; this.options.onChange();
  }

  async addSource(source: NotebookOfficeSource): Promise<void> {
    const key = `source:${source.sourceId}`;
    if (this.entries.has(key)) throw new Error("notebook.source_already_open");
    if (this.retired) throw new Error("notebook.scope_changed");
    const editor = this.options.createEditor ? await this.options.createEditor({ document: source.document, readOnly: true, presentation: "read" })
      : await (async () => {
        const tool = (await import("../../tools/standard-tools/text-editor.js")).requireStandardTextEditorTool();
        return source.document.kind === "workbook"
          ? (await tool.loadOfficeWorkbook()).createWorkbookEditor({ document: source.document, readOnly: true, presentation: "read" })
          : (await tool.loadOfficeDeck()).createDeckEditor({ document: source.document, readOnly: true, presentation: "read" });
      })();
    try {
      if (this.retired) throw new Error("notebook.scope_changed");
      const session = createOfficeSession(editor, source.owner, source.initialRevision, {
        durableCheckpoint: false, canSave: () => !this.retired && source.capabilities().actions.save.enabled,
      });
      const entry: OfficeEntry = { id: source.document.id, sessionId: `notebook-office-session-${crypto.randomUUID()}`,
        title: source.document.title, editor, session, saving: null, saveTail: null, timer: null, unsubscribers: [], conflict: false,
        knownRevision: null, source, viewReadOnly: true, presentation: "read", preparing: false, error: null };
      entry.unsubscribers.push(editor.subscribe((state) => this.editorChanged(entry, state)), session.subscribe(() => this.options.onChange()),
        source.subscribe(() => {
          if (source.pendingOperationId) entry.preparing = false;
          this.applyViewPolicy(entry); this.options.onChange();
        }));
      await this.prepareHandoff();
      this.active()?.editor.unmount(); this.entries.set(key, entry); this.activeId = key;
      source.admitRenderer(); this.options.onChange();
    } catch (error) { editor.dispose(); throw error; }
  }

  async openSource(id: string): Promise<void> {
    const key = `source:${id}`, entry = this.entries.get(key);
    if (!entry) throw new Error("notebook.source_authorization_required");
    await this.prepareHandoff(); this.active()?.editor.unmount(); this.activeId = key; this.options.onChange();
  }

  async enableSourceWriteBack(): Promise<void> {
    const entry = this.assertActive();
    if (!entry.source) throw new Error("notebook.office_source_not_open");
    if (entry.saving || entry.preparing || entry.session.getState().pendingOperationId) throw new Error("notebook.source_save_recovery_required");
    await entry.editor.flush(); entry.preparing = true; entry.error = null; this.applyViewPolicy(entry); this.options.onChange();
    try {
      const snapshot = await entry.editor.flush(); await entry.source.enableWriteBack(snapshot.document, snapshot.generation);
    } catch (error) { entry.error = error instanceof Error ? error.message : String(error); throw error; }
    finally { entry.preparing = false; this.applyViewPolicy(entry); this.options.onChange(); }
  }

  private applyViewPolicy(entry: OfficeEntry): void {
    const sourceBlocked = entry.source ? entry.presentation !== "full" || !entry.source.capabilities().actions.edit.enabled : false;
    entry.editor.setReadOnly(this.retired || entry.viewReadOnly || entry.preparing || sourceBlocked || entry.conflict || entry.session.getState().status === "conflict");
  }

  private async saveEntry(entry: OfficeEntry): Promise<void> {
    if (entry.timer) { clearTimeout(entry.timer); entry.timer = null; }
    if (entry.saving) return entry.saving;
    if (this.retired) throw new Error("notebook.scope_changed");
    if (entry.conflict) throw new Error("notebook.recovery_conflict");
    if (!entry.editor.getState().dirty && !entry.session.getState().pendingOperationId) return;
    const attemptedGeneration = entry.editor.getState().generation;
    const task = (async () => {
      try {
        do {
          entry.error = null;
          if (entry.source && !entry.session.getState().pendingOperationId) {
            await entry.editor.flush(); entry.preparing = true; this.applyViewPolicy(entry); this.options.onChange();
            try { const snapshot = await entry.editor.flush(); await entry.source.prepare(snapshot.document, snapshot.generation); }
            catch (error) { entry.error = error instanceof Error ? error.message : String(error); throw error; }
          }
          const result = entry.session.getState().pendingOperationId ? await entry.session.recoverPending() : await entry.session.save();
          if (!result) throw new Error("notebook.office_pending_operation_missing");
          if (result.status === "rejected") throw new Error(result.code);
          if (result.status !== "saved") throw new Error(result.status === "conflict" ? "notebook.revision_conflict" : "notebook.office_save_uncertain");
          if (entry.knownRevision !== null && result.revision !== String(entry.knownRevision)) {
            entry.conflict = true; throw new Error("notebook.recovery_conflict");
          }
        } while (!this.retired && entry.editor.getState().dirty);
      } catch (error) {
        if (!entry.source && !this.retired && entry.editor.getState().generation > attemptedGeneration) {
          try { await entry.session.checkpoint(); } catch { /* The prior durable intent and live draft are retained. */ }
        }
        throw error;
      } finally {
        entry.preparing = false; this.applyViewPolicy(entry);
      }
    })();
    entry.saving = task; entry.saveTail = task;
    try { await task; } finally {
      entry.saving = null;
      if (this.retired && !entry.editor.getState().dirty && !entry.session.getState().pendingOperationId) this.disposeEntry(entry);
      this.options.onChange();
    }
  }

  async saveActive(): Promise<void> { await this.saveEntry(this.assertActive()); }
  async flushAll(options?: { preserveOriginalSources: true }): Promise<void> {
    for (const entry of this.entries.values()) {
      if (entry.source && options?.preserveOriginalSources) {
        if (entry.saving) await entry.saving;
        if (entry.editor.getState().dirty || entry.session.getState().pendingOperationId) throw new Error("notebook.unsaved_original_source");
        continue;
      }
      if (entry.editor.getState().dirty || entry.session.getState().pendingOperationId) await this.saveEntry(entry);
      else if (entry.saving) await entry.saving;
    }
  }
  async waitForAcceptedSaves(): Promise<void> {
    const results = await Promise.allSettled([...this.entries.values()].map((entry) => entry.saveTail ?? Promise.resolve()));
    const failure = results.find((result) => result.status === "rejected"); if (failure?.status === "rejected") throw failure.reason;
  }
  async prepareHandoff(): Promise<void> {
    const entry = this.active(); if (!entry) return;
    await entry.editor.flush();
    if (!entry.source && !this.retired && entry.editor.getState().dirty) await entry.session.checkpoint();
  }
  async deactivate(): Promise<void> { await this.prepareHandoff(); this.active()?.editor.unmount(); this.activeId = null; this.options.onChange(); }
  mount(container: HTMLElement, presentation: OfficeEditorPresentation, readOnly: boolean): void {
    const entry = this.assertActive();
    entry.viewReadOnly = readOnly; entry.presentation = presentation; this.applyViewPolicy(entry);
    entry.editor.setPresentation(presentation); entry.editor.mount(container);
  }
  park(): void {
    const entry = this.active(); if (!entry) return;
    entry.viewReadOnly = true; this.applyViewPolicy(entry); entry.editor.unmount();
  }
  async setPresentation(presentation: OfficeEditorPresentation, readOnly: boolean): Promise<void> {
    const entry = this.assertActive(); await entry.editor.flush();
    entry.viewReadOnly = readOnly; entry.presentation = presentation; this.applyViewPolicy(entry); entry.editor.setPresentation(presentation);
  }
  async step(which: "undo" | "redo"): Promise<void> {
    const entry = this.assertActive(); if (entry.conflict) throw new Error("notebook.recovery_conflict");
    await entry.editor.flush(); await entry.editor[which]();
  }
  async rename(title: string): Promise<void> {
    const entry = this.assertActive(); if (entry.conflict) throw new Error("notebook.recovery_conflict");
    await entry.editor.flush(); entry.editor.rename(title); entry.title = entry.editor.read().title; this.options.onChange();
  }
  async readSnapshot(): Promise<NativeOfficeDocument> { return (await this.assertActive().editor.flush()).document; }
  async copy(title?: string): Promise<void> {
    const document = await this.readSnapshot(); await this.add(copyNativeOfficeDocument(document, { title: title ?? `${document.title} 副本` }));
  }
  retire(): void {
    if (this.retired) return;
    this.retired = true;
    for (const entry of this.entries.values()) {
      if (entry.timer) clearTimeout(entry.timer); entry.timer = null; entry.editor.setReadOnly(true);
      if (!entry.saving && !entry.editor.getState().dirty && !entry.session.getState().pendingOperationId) this.disposeEntry(entry);
    }
  }
  private disposeEntry(entry: OfficeEntry): void {
    if (entry.timer) clearTimeout(entry.timer);
    for (const unsubscribe of entry.unsubscribers) unsubscribe(); entry.editor.dispose();
  }
}
