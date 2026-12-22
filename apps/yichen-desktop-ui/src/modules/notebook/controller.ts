import {
  clone,
  type FlowData,
  type NotebookDocument,
  type PageSpec,
  type PageTemplate,
} from "../../tools/document-core/contracts.js";
import {
  cloneDocument,
  DocumentHistory,
  newDocument,
  validateDocument,
} from "../../tools/document-core/document-model.js";
import {
  combinePageUnit,
  stampPageUnit,
} from "../../tools/document-core/page-units.js";
import type {
  DocumentCapabilities,
  OriginalDocumentSession,
} from "../../tools/document-capabilities/index.js";
import { SourceSaveNotAppliedError } from "../../tools/document-capabilities/source-save-outcome.js";
import type { NotebookCheckpoint } from "../../../../../.tmp/yichen-contracts/index.js";
import {
  notebookOperationId,
  type NotebookRepositoryPort,
} from "./repository.js";
import { NotebookOfficeSessions, type NotebookOfficeViewState } from "./office-sessions.js";
import type { OfficeSummary } from "./office-record.js";
import { copyNativeOfficeDocument, readNativeOfficeBytes, type NativeOfficeDocument, type OfficeDocumentKind, type OfficeOwnerIdentity } from "../../tools/office/index.js";
import { decodeNative } from "../../tools/document-core/document-model.js";
import type { NotebookOfficeSource } from "./office-source.js";

export type NotebookPresentation = "read" | "quick" | "full";
export type SaveState =
  | "loading"
  | "saved"
  | "dirty"
  | "saving"
  | "error"
  | "conflict";
export interface NotebookSourceDescriptor {
  kind: "original_file" | "artifact" | "field";
  sourceId: string;
  displayName: string;
  format?: "native" | "native_office" | "xlsx" | "pptx";
}
export type NotebookCurrentBinding =
  | { kind: "library" }
  | { kind: "document"; documentId: string }
  | { kind: "source"; sourceId: string };
export interface NotebookProjectionLease {
  readonly generation: number;
  readonly projectionId: string;
  readonly readOnly: boolean;
  isCurrent(): boolean;
  release(): void;
}
export interface NotebookControllerSnapshot {
  office: NotebookOfficeViewState | null;
  officeDocs: OfficeSummary[];
  officeRecoveryDrafts: NotebookCheckpoint[];
  officeAvailable: boolean;
  docs: NotebookDocument[];
  doc: NotebookDocument | null;
  documentSessionId: string | null;
  templates: PageTemplate[];
  templateWarnings: string[];
  templatesLoading: boolean;
  saveState: SaveState;
  error: string;
  transitioning: boolean;
  canUndo: boolean;
  canRedo: boolean;
  source: NotebookSourceDescriptor | null;
  sourceSession: OriginalDocumentSession | null;
  sourceCapabilities: DocumentCapabilities | null;
  currentBinding: NotebookCurrentBinding;
  recoveryDrafts: NotebookCheckpoint[];
  retired: boolean;
}
interface SaveAttempt {
  operationId: string;
  document: NotebookDocument;
  generation: number;
  expectedRevision: number | null;
}
interface NativeSession {
  sessionId: string;
  document: NotebookDocument;
  history: DocumentHistory;
  generation: number;
  savedGeneration: number;
  baseRevision: number | null;
  blocked: boolean;
  error: string;
  draftId: string;
  checkpointRevision: number | null;
  checkpointGeneration: number;
  attempt: SaveAttempt | null;
  saving: Promise<void> | null;
  saveTail: Promise<void> | null;
  target?: {
    capabilities: DocumentCapabilities;
    save(
      document: NotebookDocument,
      expectedRevision: number | null,
      operationId: string,
    ): Promise<NotebookDocument>;
    readCurrent?(): Promise<NotebookDocument | null>;
  };
}
interface RetainedResource {
  value: unknown;
  dispose?: (value: unknown) => void | Promise<void>;
}
export interface NotebookControllerOptions {
  instanceId: string;
  repository: (retryOpen: boolean) => Promise<NotebookRepositoryPort>;
  autosaveMs?: number;
  exportBytes?: (
    bytes: Uint8Array,
    name: string,
    mime: string,
    extension: string,
  ) => Promise<"saved" | "cancelled">;
}

type NotebookOpenError = { code?: unknown; category?: unknown; retryability?: unknown };

export function canRetryNotebookOpen(error: unknown): boolean {
  const failure = error as NotebookOpenError | undefined;
  return (failure?.code === "notebook.migration_space_insufficient" || failure?.code === "notebook.migration_busy") &&
    (failure.category == null || failure.category === "dependency_unavailable") &&
    (failure.retryability == null || failure.retryability === "manual");
}

export function notebookOpenFailureMessage(error: unknown): string {
  const code = (error as NotebookOpenError | undefined)?.code;
  if (canRetryNotebookOpen(error)) {
    return code === "notebook.migration_space_insufficient"
      ? "笔记本升级需要更多磁盘空间。释放空间后重新打开笔记本，原有内容已保留。"
      : "笔记本存储正在使用。等待当前操作结束后重新打开笔记本，原有内容已保留。";
  }
  if (code === "notebook.migration_backup_conflict")
    return "笔记本升级备份无法核验，升级已停止。请保留原库和备份，不要手动移动或删除。";
  if (code === "identity.authentication_required" || code === "remote.request_context_changed" || code === "notebook.scope_mismatch" ||
      code === "notebook.scope_changed" || (error instanceof Error && error.message === "notebook.scope_changed"))
    return "笔记本的登录状态或工作区已变更，请在本人工作区重新打开。";
  if (code === "notebook.source_authorization_required" ||
      (error instanceof Error && error.message === "notebook.source_authorization_required"))
    return "笔记本来源未获授权，请重新选择文件。";
  return "笔记本未能打开。";
}

const initialSnapshot = (): NotebookControllerSnapshot => ({
  office: null, officeDocs: [], officeRecoveryDrafts: [], officeAvailable: false,
  docs: [],
  doc: null,
  documentSessionId: null,
  templates: [],
  templateWarnings: [],
  templatesLoading: true,
  saveState: "loading",
  error: "",
  transitioning: false,
  canUndo: false,
  canRedo: false,
  source: null,
  sourceSession: null,
  recoveryDrafts: [],
  retired: false,
  sourceCapabilities: null,
  currentBinding: { kind: "library" },
});

export class NotebookController {
  readonly instanceId: string;
  readonly sessionId = `notebook-session-${crypto.randomUUID()}`;
  readonly current: { current: NotebookDocument | null } = { current: null };
  private snapshot = initialSnapshot();
  private readonly listeners = new Set<() => void>();
  private readonly sessions = new Map<string, NativeSession>();
  private readonly resources = new Map<string, RetainedResource>();
  private readonly handoffGuards = new Map<string, () => Promise<void>>();
  private readonly nativeSources = new Map<
    string,
    { source: NotebookSourceDescriptor; session: NativeSession }
  >();
  private readonly originalSources = new Map<
    string,
    { source: NotebookSourceDescriptor; session: OriginalDocumentSession }
  >();
  private readonly sourcePresentations = new WeakMap<
    OriginalDocumentSession,
    { mode: NotebookPresentation; task: Promise<void> }
  >();
  private start: Promise<void> | null = null;
  private openCanRetry = false;
  private repository: NotebookRepositoryPort | null = null;
  private timer: ReturnType<typeof setTimeout> | null = null;
  private projectionGeneration = 0;
  private activeProjection: {
    generation: number;
    projectionId: string;
    readOnly: boolean;
  } | null = null;
  private transitionLock = false;
  private runtimeFlushLock = false;
  private templatesRequest = 0;
  private sourceUnsubscribe: (() => void) | null = null;
  private viewState: unknown;
  private retired = false;
  private activeSession: NativeSession | null = null;
  private officeSessions: NotebookOfficeSessions | null = null;
  private officeDraftRefresh: Promise<void> | null = null;

  constructor(private readonly options: NotebookControllerOptions) {
    this.instanceId = options.instanceId;
  }

  getSnapshot = (): NotebookControllerSnapshot => this.snapshot;
  get currentBinding(): NotebookCurrentBinding {
    return this.snapshot.currentBinding;
  }
  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };

  private publish(change: Partial<NotebookControllerSnapshot>): void {
    this.snapshot = { ...this.snapshot, ...change };
    this.current.current = this.snapshot.doc;
    for (const listener of this.listeners) listener();
  }

  ready(options?: { retryOpen?: true }): Promise<void> {
    if (this.retired)
      return Promise.reject(new Error("notebook.scope_changed"));
    const previous = this.start;
    const retryOpen = options?.retryOpen === true;
    if (previous && !(retryOpen && this.openCanRetry)) return previous;
    this.openCanRetry = false;
    this.start = Promise.resolve().then(async () => {
      try {
        if (this.retired) throw new Error("notebook.scope_changed");
        if (previous) this.publish({ saveState: "loading", error: "", templatesLoading: true });
        let repository: NotebookRepositoryPort;
        try {
          repository = await this.options.repository(retryOpen);
        } catch (error) {
          this.openCanRetry = !this.retired && canRetryNotebookOpen(error);
          throw error;
        }
        if (this.retired) throw new Error("notebook.scope_changed");
        this.repository = repository;
        const [documents, checkpoints, officeDocs, officeDrafts] = await Promise.all([
          repository.list(),
          repository.checkpoints(this.instanceId),
          repository.office?.list() ?? Promise.resolve([]),
          repository.office?.checkpoints(this.instanceId) ?? Promise.resolve([]),
        ]);
        if (this.retired) throw new Error("notebook.scope_changed");
        if (repository.office) {
          this.officeSessions = new NotebookOfficeSessions({ instanceId: this.instanceId, repository: repository.office,
            autosaveMs: this.options.autosaveMs ?? 650, onChange: () => this.publishOffice(),
            onSaved: (summary) => this.publish({ officeDocs: this.snapshot.officeDocs.some((value) => value.id === summary.id)
              ? this.snapshot.officeDocs.map((value) => value.id === summary.id && value.revision <= summary.revision ? summary : value) : [...this.snapshot.officeDocs, summary] }),
          });
          this.handoffGuards.set("office:owner", () => this.officeSessions!.prepareHandoff());
        }
        this.publish({
          docs: documents,
          recoveryDrafts: checkpoints,
          officeDocs, officeRecoveryDrafts: officeDrafts, officeAvailable: !!repository.office,
          saveState: "saved",
        });
        if (documents[0])
          this.activate(
            this.createSession(documents[0], documents[0].revision),
          );
        else if (officeDocs[0]) await this.officeSessions!.open(officeDocs[0].id);
        await this.refreshTemplates();
      } catch (error) {
        if (!this.retired)
          this.publish({
            saveState: "error",
            error: notebookOpenFailureMessage(error),
            templatesLoading: false,
          });
        throw error;
      }
    });
    return this.start;
  }

  private publishOffice(): void {
    if (this.retired) return;
    const office = this.officeSessions?.snapshot() ?? null;
    if (!office) { if (this.snapshot.office) this.publish({ office: null }); return; }
    const changed = office.sessionId !== this.snapshot.office?.sessionId;
    this.activeSession = null;
    this.sourceUnsubscribe?.(); this.sourceUnsubscribe = null;
    this.publish({ office, doc: null, documentSessionId: null,
      source: office.source ? { kind: "original_file", sourceId: office.source.sourceId, displayName: office.source.displayName, format: office.source.format } : null,
      sourceSession: null, sourceCapabilities: office.source?.capabilities ?? null,
      canUndo: office.canUndo, canRedo: office.canRedo,
      saveState: office.saveStatus === "saving" ? "saving" : office.saveStatus === "conflict" ? "conflict"
        : office.saveStatus === "failed" || office.saveStatus === "uncertain" ? "error" : office.dirty ? "dirty" : "saved",
      error: office.error ?? (office.saveStatus === "uncertain" ? "notebook.office_save_uncertain" : ""),
      ...(changed ? { currentBinding: office.source ? { kind: "source", sourceId: office.source.sourceId } as const : { kind: "document", documentId: office.documentId } as const } : {}),
    });
    if (!office.dirty && !office.pendingOperationId && office.saveStatus === "idle"
      && this.snapshot.officeRecoveryDrafts.some((draft) => draft.document_id === office.documentId)) {
      void this.refreshOfficeRecoveryDrafts().catch(() => {});
    }
  }

  private refreshOfficeRecoveryDrafts(): Promise<void> {
    if (this.officeDraftRefresh) return this.officeDraftRefresh;
    const owner = this.repository?.office; if (!owner || this.retired) return Promise.resolve();
    const task = owner.checkpoints(this.instanceId).then((drafts) => { if (!this.retired) this.publish({ officeRecoveryDrafts: drafts }); });
    this.officeDraftRefresh = task;
    void task.finally(() => { if (this.officeDraftRefresh === task) this.officeDraftRefresh = null; }).catch(() => {});
    return task;
  }

  private createSession(
    document: NotebookDocument,
    baseRevision: number | null,
    register = true,
  ): NativeSession {
    const session: NativeSession = {
      sessionId: `notebook-document-session-${crypto.randomUUID()}`,
      document: validateDocument(document),
      history: new DocumentHistory(),
      generation: 0,
      savedGeneration: 0,
      baseRevision,
      blocked: false,
      error: "",
      draftId: `draft-${crypto.randomUUID()}`,
      checkpointRevision: null,
      checkpointGeneration: 0,
      attempt: null,
      saving: null,
      saveTail: null,
    };
    if (register) this.sessions.set(document.id, session);
    return session;
  }

  private active(): NativeSession | null {
    return this.activeSession;
  }
  private activate(session: NativeSession): void {
    this.activeSession = session;
    this.sourceUnsubscribe?.();
    this.sourceUnsubscribe = null;
    this.publish({
      doc: session.document,
      documentSessionId: session.sessionId,
      source: null,
      sourceSession: null,
      sourceCapabilities: null,
      canUndo: session.history.canUndo,
      canRedo: session.history.canRedo,
      saveState: session.blocked
        ? "conflict"
        : session.error
          ? "error"
          : session.generation === session.savedGeneration
            ? "saved"
            : "dirty",
      error: session.error,
    });
  }

  private publishDocument(session: NativeSession): void {
    if (session.target) {
      if (this.activeSession === session)
        this.publish({
          doc: session.document,
          canUndo: session.history.canUndo,
          canRedo: session.history.canRedo,
        });
      return;
    }
    const exists = this.snapshot.docs.some(
      (document) => document.id === session.document.id,
    );
    const docs = exists
      ? this.snapshot.docs.map((document) =>
          document.id === session.document.id ? session.document : document,
        )
      : [...this.snapshot.docs, session.document];
    this.publish({
      docs,
      ...(this.snapshot.doc?.id === session.document.id
        ? {
            doc: session.document,
            canUndo: session.history.canUndo,
            canRedo: session.history.canRedo,
          }
        : {}),
    });
  }

  attachProjection(input: {
    projectionId: string;
    readOnly: boolean;
  }): NotebookProjectionLease {
    const generation = ++this.projectionGeneration;
    const active = { ...input, generation };
    this.activeProjection = active;
    const lease: NotebookProjectionLease = {
      ...active,
      isCurrent: () => !this.retired && !this.runtimeFlushLock && this.activeProjection === active,
      release: () => {
        if (this.activeProjection === active) {
          try { this.officeSessions?.park(); }
          catch (error) { this.publish({ error: this.message(error) }); }
          this.activeProjection = null;
        }
      },
    };
    return Object.freeze(lease);
  }

  assertWritable(lease?: NotebookProjectionLease): void {
    if (this.retired) throw new Error("notebook.scope_changed");
    if (this.runtimeFlushLock) throw new Error("notebook.runtime_flush_in_progress");
    if (lease && (!lease.isCurrent() || lease.readOnly))
      throw new Error("notebook.projection_readonly");
  }

  getViewState<T>(): T | undefined {
    return this.viewState as T | undefined;
  }
  setViewState(value: unknown, lease?: NotebookProjectionLease | null): void {
    if (this.retired || lease === null || (lease && !lease.isCurrent())) return;
    this.viewState = value;
  }

  retainResource<T>(
    key: string,
    create: () => T,
    dispose?: (value: T) => void | Promise<void>,
  ): T {
    const existing = this.resources.get(key);
    if (existing) return existing.value as T;
    if (this.retired) throw new Error("notebook.scope_changed");
    const value = create();
    this.resources.set(key, {
      value,
      ...(dispose ? { dispose: (owned: unknown) => dispose(owned as T) } : {}),
    });
    return value;
  }

  registerHandoffGuard(key: string, guard: () => Promise<void>): () => void {
    this.handoffGuards.set(key, guard);
    return () => {
      if (this.handoffGuards.get(key) === guard) this.handoffGuards.delete(key);
    };
  }

  async prepareHandoff(): Promise<void> {
    if (this.retired) throw new Error("notebook.scope_changed");
    await Promise.all([...this.handoffGuards.values()].map((guard) => guard()));
  }

  /** The host must also block UI input while preparing exit/logout. */
  lockRuntimeFlush(): () => void {
    if (this.retired) throw new Error("notebook.scope_changed");
    if (this.transitionLock || this.runtimeFlushLock)
      throw new Error("notebook.transition_in_progress");
    this.runtimeFlushLock = true;
    return () => { this.runtimeFlushLock = false; this.publish({}); };
  }

  async waitForAcceptedSaves(): Promise<void> {
    const results = await Promise.allSettled([
      ...[...this.sessions.values(), ...[...this.nativeSources.values()].map(value => value.session)]
        .map(session => session.saveTail ?? Promise.resolve()),
      ...[...this.originalSources.values()].map(value => value.session.waitForPendingSave()),
      this.officeSessions?.waitForAcceptedSaves() ?? Promise.resolve(),
    ]);
    const failure = results.find(result => result.status === "rejected");
    if (failure?.status === "rejected") throw failure.reason;
  }

  setSourcePresentation(
    mode: NotebookPresentation,
    lease?: NotebookProjectionLease,
  ): Promise<void> {
    if (this.runtimeFlushLock)
      return Promise.reject(new Error("notebook.runtime_flush_in_progress"));
    if (
      this.retired ||
      (lease && (!lease.isCurrent() || (lease.readOnly && mode !== "read")))
    )
      return Promise.reject(new Error("notebook.projection_readonly"));
    const session = this.snapshot.sourceSession;
    if (!session) return Promise.resolve();
    const prior = this.sourcePresentations.get(session);
    if (prior?.mode === mode) return prior.task;
    const task = session.setPresentation(mode);
    const request = { mode, task };
    this.sourcePresentations.set(session, request);
    void task.catch(() => {
      if (this.sourcePresentations.get(session) === request)
        this.sourcePresentations.delete(session);
    });
    return task;
  }

  canPresent(presentation: NotebookPresentation): {
    available: boolean;
    reason?: string;
  } {
    if (this.retired)
      return { available: false, reason: "notebook.scope_changed" };
    const source = this.snapshot.sourceSession?.getSnapshot();
    const capabilities =
      source?.capabilities ?? this.snapshot.sourceCapabilities;
    if (!capabilities) return { available: true };
    const action =
      capabilities.actions[presentation === "read" ? "read" : presentation];
    return action.enabled
      ? { available: true }
      : { available: false, reason: String(action.reason ?? "unsupported") };
  }

  mutate(
    change: (draft: NotebookDocument) => void,
    group?: string,
    lease?: NotebookProjectionLease,
  ): void {
    this.assertWritable(lease);
    const session = this.active();
    if (!session || this.transitionLock) return;
    if (session.target && !session.target.capabilities.actions.edit.enabled)
      throw new Error("notebook.source_readonly");
    if (session.blocked) throw new Error("notebook.revision_conflict");
    const before = session.document;
    const next = session.history.transact(before, change, group);
    if (JSON.stringify(before) === JSON.stringify(next)) return;
    session.document = { ...next, updatedAt: new Date().toISOString() };
    session.generation++;
    this.publishDocument(session);
    this.publish({ saveState: "dirty" });
    this.schedule();
  }

  private schedule(): void {
    if (this.timer) clearTimeout(this.timer);
    this.timer = setTimeout(() => {
      this.timer = null;
      void this.flush().catch(() => {});
    }, this.options.autosaveMs ?? 650);
  }

  private async checkpoint(
    session: NativeSession,
    document: NotebookDocument,
    generation: number,
  ): Promise<void> {
    if (
      session.checkpointRevision !== null &&
      session.checkpointGeneration >= generation
    )
      return;
    const value = await this.repository!.checkpoint({
      instanceId: this.instanceId,
      draftId: session.draftId,
      document,
      expectedCheckpointRevision: session.checkpointRevision,
      baseRevision: session.baseRevision,
      generation,
    });
    session.checkpointRevision = value.revision;
    session.checkpointGeneration = generation;
  }

  flush = async (options?: { preserveOriginalSources: true }): Promise<void> => {
    if (this.runtimeFlushLock && !options?.preserveOriginalSources)
      throw new Error("notebook.runtime_flush_in_progress");
    if (this.timer) {
      clearTimeout(this.timer);
      this.timer = null;
    }
    if (options?.preserveOriginalSources) {
      if (!this.runtimeFlushLock) throw new Error("notebook.runtime_flush_not_locked");
      const originals = [...this.originalSources.values()];
      const nativeSources = [...this.nativeSources.values()];
      const results = await Promise.allSettled([
        ...originals.map(value => value.session.waitForPendingSave()),
        ...nativeSources.map(value => value.session.saveTail ?? Promise.resolve()),
      ]);
      const failure = results.find(result => result.status === "rejected");
      if (failure?.status === "rejected") throw failure.reason;
      if (originals.some(value => value.session.getSnapshot().dirty) ||
          nativeSources.some(value => value.session.generation !== value.session.savedGeneration))
        throw new Error("notebook.unsaved_original_source");
      for (const session of this.sessions.values()) await this.flushNativeSession(session);
      await this.officeSessions?.flushAll(options);
      return;
    }
    if (this.snapshot.office) return this.officeSessions!.saveActive();
    if (this.snapshot.sourceSession) {
      const source = this.snapshot.sourceSession;
      const state = source.getSnapshot();
      if (state.dirty || state.saving || state.saveResultPending)
        await source.save();
      return;
    }
    const session = this.active();
    if (!session) return;
    return this.flushNativeSession(session);
  };

  private async flushNativeSession(session: NativeSession): Promise<void> {
    if (session.saving) return session.saving;
    if (this.retired) throw new Error("notebook.scope_changed");
    if (session.blocked) throw new Error("notebook.revision_conflict");
    if (
      session.target &&
      !session.target.capabilities.actions.save.enabled &&
      session.generation !== session.savedGeneration
    )
      throw new Error("notebook.source_reauthorization_required");
    if (!this.repository || session.generation === session.savedGeneration)
      return;
    const task = (async () => {
      let lastAttempt: SaveAttempt | null = null;
      try {
        while (session.savedGeneration < session.generation) {
          if (this.retired) throw new Error("notebook.scope_changed");
          if (this.snapshot.doc?.id === session.document.id)
            this.publish({ saveState: "saving" });
          // Keep an uncertain operation's exact payload/generation until its receipt resolves.
          const attempt = session.attempt ?? {
            operationId: notebookOperationId(),
            document: clone(session.document),
            generation: session.generation,
            expectedRevision: session.baseRevision,
          };
          lastAttempt = attempt;
          if (!session.target)
            await this.checkpoint(
              session,
              attempt.document,
              attempt.generation,
            );
          // A checkpoint is not a document commit. Freeze the operation only once sent to its owner.
          session.attempt = attempt;
          const saved = session.target
            ? await session.target.save(
                attempt.document,
                attempt.expectedRevision,
                attempt.operationId,
              )
            : await this.repository!.save(
                attempt.document,
                attempt.expectedRevision,
                {
                  operationId: attempt.operationId,
                  draftId: session.draftId,
                  draftGeneration: attempt.generation,
                },
              );
          session.baseRevision = saved.revision;
          session.document = {
            ...session.document,
            revision: saved.revision,
            updatedAt: saved.updatedAt,
          };
          session.savedGeneration = attempt.generation;
          session.attempt = null;
          // Commit removed only the checkpoint matching this generation in the same transaction.
          if (session.checkpointGeneration === attempt.generation) {
            session.checkpointRevision = null;
            session.checkpointGeneration = 0;
          }
          this.publishDocument(session);
        }
        session.error = "";
        if (this.snapshot.doc?.id === session.document.id)
          this.publish({ saveState: "saved", error: "" });
      } catch (error) {
        const code = this.message(error);
        if (error instanceof SourceSaveNotAppliedError ||
            (!session.target && code === "notebook.document_too_large"))
          session.attempt = null;
        session.error = code;
        session.blocked =
          (error as { code?: string })?.code === "REVISION_CONFLICT" ||
          /source_changed/.test(code);
        if (
          session.target &&
          /reference_expired|permission_denied|source_changed|scope_mismatch|authentication_required/.test(
            code,
          )
        ) {
          const reason = /reference_expired/.test(code)
            ? "reference_expired"
            : /source_changed/.test(code)
              ? "source_changed"
              : "permission_denied";
          const prior = session.target.capabilities;
          const actions = { ...prior.actions };
          for (const action of [
            "edit",
            "save",
            "quick",
            "nativeObjects",
            "annotations",
            "pageOperations",
          ] as const)
            actions[action] = { enabled: false, reason };
          session.target.capabilities = { ...prior, actions };
          if (this.activeSession === session)
            this.publish({ sourceCapabilities: session.target.capabilities });
        }
        // New edits accepted while save was in flight are a newer recoverable draft.
        if (
          !session.target &&
          lastAttempt &&
          session.generation > lastAttempt.generation &&
          !this.retired
        ) {
          try {
            await this.checkpoint(
              session,
              clone(session.document),
              session.generation,
            );
          } catch {
            /* Keep both in-memory draft and the prior durable checkpoint. */
          }
        }
        if (this.snapshot.doc?.id === session.document.id)
          this.publish({
            saveState: session.blocked ? "conflict" : "error",
            error: this.message(error),
          });
        throw error;
      }
    })();
    session.saving = task;
    session.saveTail = task;
    void task.catch(() => {});
    try {
      await task;
    } finally {
      session.saving = null;
    }
  }

  private async transition<T>(
    operation: () => Promise<T>,
    lease?: NotebookProjectionLease,
  ): Promise<T> {
    this.assertWritable(lease);
    if (this.transitionLock) throw new Error("notebook.transition_in_progress");
    this.transitionLock = true;
    this.publish({ transitioning: true });
    try {
      await this.ready();
      await this.prepareHandoff();
      return await operation();
    } finally {
      this.transitionLock = false;
      this.publish({ transitioning: false });
    }
  }

  private requireOffice(): NotebookOfficeSessions {
    if (!this.officeSessions) throw new Error("notebook.office_owner_unavailable");
    return this.officeSessions;
  }

  getOfficeOwnerIdentity(): OfficeOwnerIdentity {
    if (this.retired || !this.repository?.office) throw new Error("notebook.office_owner_unavailable");
    return { ...this.repository.office.identity };
  }

  async setOfficeSource(source: NotebookOfficeSource): Promise<void> {
    if (this.retired) throw new Error("notebook.scope_changed");
    await this.flush(); await this.requireOffice().addSource(source);
  }

  async enableOfficeSourceWriteBack(lease?: NotebookProjectionLease): Promise<void> {
    this.assertWritable(lease);
    if (this.runtimeFlushLock || this.transitionLock) throw new Error("notebook.transition_in_progress");
    await this.requireOffice().enableSourceWriteBack();
  }

  private async selectOffice(id: string, lease?: NotebookProjectionLease): Promise<void> {
    if (lease && !lease.isCurrent()) throw new Error("notebook.projection_superseded");
    return this.transition(async () => {
      await this.flush(); await this.requireOffice().open(id);
      this.publish({ currentBinding: { kind: "document", documentId: id } });
    });
  }

  async addOffice(kind: OfficeDocumentKind, title: string, lease?: NotebookProjectionLease): Promise<void> {
    return this.transition(async () => { await this.flush(); await this.requireOffice().create(kind, title); }, lease);
  }

  async importOffice(document: NativeOfficeDocument, lease?: NotebookProjectionLease): Promise<void> {
    return this.transition(async () => {
      await this.flush(); await this.requireOffice().add(copyNativeOfficeDocument(document));
    }, lease);
  }

  async importNativeCopy(bytes: Uint8Array, displayName: string, lease?: NotebookProjectionLease): Promise<void> {
    if (displayName.toLowerCase().endsWith(".ycoffice")) {
      const result = readNativeOfficeBytes(bytes);
      if (result.status !== "opened") throw result.error;
      return this.importOffice(result.document, lease);
    }
    const document = decodeNative(new TextDecoder("utf-8", { fatal: true }).decode(bytes));
    await this.addCopy(document, `${document.title}（导入副本）`, lease);
  }

  async copyOffice(title?: string, lease?: NotebookProjectionLease): Promise<void> {
    return this.transition(async () => { await this.requireOffice().copy(title); }, lease);
  }

  private async recoverOfficeDraft(draftId: string, lease?: NotebookProjectionLease): Promise<void> {
    return this.transition(async () => {
      await this.flush();
      const draft = this.snapshot.officeRecoveryDrafts.find((value) => value.draft_id === draftId);
      if (!draft) throw new Error("notebook.draft_not_found");
      await this.requireOffice().recover(draft);
      await this.refreshOfficeRecoveryDrafts();
    }, lease);
  }

  mountOfficeView(container: HTMLElement, presentation: NotebookPresentation, lease: NotebookProjectionLease): () => void {
    if (!lease.isCurrent() || this.retired) throw new Error("notebook.projection_superseded");
    const sessionId = this.snapshot.office?.sessionId;
    this.requireOffice().mount(container, presentation, lease.readOnly);
    return () => {
      if (lease.isCurrent() && this.snapshot.office?.sessionId === sessionId) this.officeSessions?.park();
    };
  }

  async setOfficePresentation(mode: NotebookPresentation, lease: NotebookProjectionLease): Promise<void> {
    if (!lease.isCurrent() || (lease.readOnly && mode !== "read")) throw new Error("notebook.projection_readonly");
    await this.requireOffice().setPresentation(mode, lease.readOnly);
  }

  async officeStep(which: "undo" | "redo", lease?: NotebookProjectionLease): Promise<void> {
    this.assertWritable(lease); if (this.transitionLock) throw new Error("notebook.transition_in_progress");
    await this.requireOffice().step(which);
  }

  async renameOffice(title: string, lease?: NotebookProjectionLease): Promise<void> {
    this.assertWritable(lease); if (this.transitionLock) throw new Error("notebook.transition_in_progress");
    await this.requireOffice().rename(title);
  }

  async readOfficeSnapshot(lease?: NotebookProjectionLease): Promise<NativeOfficeDocument> {
    if (this.retired || (lease && !lease.isCurrent())) throw new Error("notebook.projection_superseded");
    return this.requireOffice().readSnapshot();
  }

  async select(id: string, lease?: NotebookProjectionLease): Promise<void> {
    if (this.snapshot.officeDocs.some((value) => value.id === id) || this.officeSessions?.has(id)) return this.selectOffice(id, lease);
    // Selecting is navigation, not a content mutation, including in a read projection.
    if (lease && !lease.isCurrent())
      throw new Error("notebook.projection_superseded");
    return this.transition(async () => {
      if (this.snapshot.doc?.id === id && !this.snapshot.source) {
        this.publish({ currentBinding: { kind: "document", documentId: id } });
        return;
      }
      await this.flush();
      await this.officeSessions?.deactivate();
      let session = this.sessions.get(id);
      if (!session) {
        const document = await this.repository!.load(id);
        if (!document) throw new Error("notebook.document_not_found");
        session = this.createSession(document, document.revision);
      }
      this.activate(session);
      this.publish({ currentBinding: { kind: "document", documentId: id } });
    });
  }

  async add(
    title: string,
    content?: FlowData,
    page?: PageSpec,
    template?: PageTemplate,
    kind: "paged" | "canvas" = "paged",
    lease?: NotebookProjectionLease,
  ): Promise<NotebookDocument> {
    return this.transition(async () => {
      await this.flush();
      await this.officeSessions?.deactivate();
      const next = newDocument(
        title,
        template?.unit
          ? combinePageUnit(stampPageUnit(template.unit))
          : content,
        page,
      );
      next.kind = kind;
      if (kind === "canvas")
        next.canvas = {
          version: 1,
          templateId: "official.infinite-canvas",
          nodes: [],
        };
      if (template?.unit && kind !== "canvas")
        next.pageUnit = clone(template.unit);
      if (template)
        next.templateStamp = {
          sourceId: template.id,
          name: template.name,
          createdAt: template.createdAt,
        };
      const session = this.createSession(next, null);
      session.generation = 1;
      this.activate(session);
      this.publishDocument(session);
      this.publish({
        currentBinding: { kind: "document", documentId: session.document.id },
      });
      await this.flush();
      return session.document;
    }, lease);
  }

  async addCopy(
    source: NotebookDocument,
    title: string,
    lease?: NotebookProjectionLease,
  ): Promise<NotebookDocument> {
    const fromCurrent = source === this.active()?.document;
    return this.transition(async () => {
      if (
        !this.active()?.blocked &&
        this.snapshot.saveState !== "error" &&
        this.snapshot.saveState !== "conflict"
      )
        await this.flush();
      await this.officeSessions?.deactivate();
      const copySource =
        fromCurrent && this.active()?.document.id === source.id
          ? this.active()!.document
          : source;
      const session = this.createSession(
        cloneDocument(copySource, title),
        null,
      );
      session.generation = 1;
      this.activate(session);
      this.publishDocument(session);
      this.publish({
        currentBinding: { kind: "document", documentId: session.document.id },
      });
      await this.flush();
      return session.document;
    }, lease);
  }

  step(
    which: "undo" | "redo",
    lease?: NotebookProjectionLease,
  ): NotebookDocument | null {
    this.assertWritable(lease);
    const session = this.active();
    if (!session || this.transitionLock) return null;
    if (session.target && !session.target.capabilities.actions.edit.enabled)
      throw new Error("notebook.source_readonly");
    if (session.blocked) throw new Error("notebook.revision_conflict");
    const document = session.history[which](session.document);
    if (!document) return null;
    session.document = document;
    session.generation++;
    this.publishDocument(session);
    this.publish({ saveState: "dirty" });
    this.schedule();
    return document;
  }

  async refreshTemplates(): Promise<void> {
    const request = ++this.templatesRequest;
    this.publish({ templatesLoading: true });
    try {
      if (!this.repository) throw new Error("notebook.store_unavailable");
      const report = await this.repository.readTemplates();
      if (!this.retired && request === this.templatesRequest)
        this.publish({
          templates: report.templates,
          templateWarnings: report.warnings,
        });
    } catch (error) {
      if (!this.retired && request === this.templatesRequest)
        this.publish({
          templateWarnings: [
            `Template catalog could not be read. Stored data was left unchanged. ${this.message(error)}`,
          ],
        });
    } finally {
      if (!this.retired && request === this.templatesRequest)
        this.publish({ templatesLoading: false });
    }
  }

  async saveTemplate(
    template: PageTemplate,
    lease?: NotebookProjectionLease,
  ): Promise<void> {
    this.assertWritable(lease);
    await this.ready();
    await this.repository!.saveTemplate(template);
    await this.refreshTemplates();
  }
  async deleteTemplate(
    id: string,
    lease?: NotebookProjectionLease,
  ): Promise<void> {
    this.assertWritable(lease);
    await this.ready();
    await this.repository!.deleteTemplate(id);
    await this.refreshTemplates();
  }

  async recoverDraft(
    draftId: string,
    lease?: NotebookProjectionLease,
  ): Promise<void> {
    if (this.snapshot.officeRecoveryDrafts.some((value) => value.draft_id === draftId)) return this.recoverOfficeDraft(draftId, lease);
    await this.transition(async () => {
      await this.flush();
      await this.officeSessions?.deactivate();
      const value = this.snapshot.recoveryDrafts.find(
        (draft) => draft.draft_id === draftId,
      );
      if (!value) throw new Error("notebook.draft_not_found");
      const session = this.createSession(
        validateDocument(value.document),
        value.base_revision,
      );
      session.draftId = value.draft_id;
      session.checkpointRevision = value.revision;
      session.checkpointGeneration = value.generation;
      session.generation = value.generation;
      session.savedGeneration = Math.max(0, value.generation - 1);
      const current = await this.repository!.load(value.document_id);
      session.blocked = (current?.revision ?? null) !== value.base_revision;
      this.activate(session);
      this.publishDocument(session);
      this.publish({
        currentBinding: { kind: "document", documentId: session.document.id },
      });
      if (session.blocked)
        this.publish({ error: "notebook.recovery_conflict" });
    }, lease);
  }

  async setSource(
    source: NotebookSourceDescriptor,
    session: OriginalDocumentSession,
  ): Promise<void> {
    if (this.retired) throw new Error("notebook.scope_changed");
    if (this.snapshot.sourceSession === session) return;
    await this.flush();
    await this.officeSessions?.deactivate();
    this.originalSources.set(source.sourceId, { source, session });
    this.registerHandoffGuard(`source:${source.sourceId}`, () =>
      session.waitForComposition(),
    );
    this.activateOriginalSource(source, session);
  }

  private activateOriginalSource(
    source: NotebookSourceDescriptor,
    session: OriginalDocumentSession,
  ): void {
    this.sourceUnsubscribe?.();
    const publishSource = () => {
      if (this.snapshot.sourceSession !== session) return;
      const value = session.getSnapshot();
      this.publish({
        saveState: value.saving
          ? "saving"
          : value.error
            ? "error"
            : value.dirty
              ? "dirty"
              : "saved",
        error: value.error ?? "",
        sourceCapabilities: value.capabilities,
      });
    };
    this.activeSession = null;
    this.publish({
      doc: null,
      documentSessionId: null,
      source,
      sourceSession: session,
      currentBinding: { kind: "source", sourceId: source.sourceId },
      canUndo: false,
      canRedo: false,
      error: "",
    });
    this.sourceUnsubscribe = session.subscribe(publishSource);
    publishSource();
  }

  async setNativeSource(input: {
    source: NotebookSourceDescriptor;
    document: NotebookDocument;
    capabilities: DocumentCapabilities;
    save(
      document: NotebookDocument,
      expectedRevision: number | null,
      operationId: string,
    ): Promise<NotebookDocument>;
    readCurrent?(): Promise<NotebookDocument | null>;
  }): Promise<void> {
    if (this.retired) throw new Error("notebook.scope_changed");
    await this.flush();
    await this.officeSessions?.deactivate();
    const session = this.createSession(
      input.document,
      input.document.revision,
      false,
    );
    session.target = {
      capabilities: input.capabilities,
      save: input.save,
      ...(input.readCurrent ? { readCurrent: input.readCurrent } : {}),
    };
    this.nativeSources.set(input.source.sourceId, {
      source: input.source,
      session,
    });
    this.activateNativeSource(input.source, session);
  }

  private activateNativeSource(
    source: NotebookSourceDescriptor,
    session: NativeSession,
  ): void {
    this.sourceUnsubscribe?.();
    this.sourceUnsubscribe = null;
    this.activeSession = session;
    this.publish({
      doc: session.document,
      documentSessionId: session.sessionId,
      source,
      sourceSession: null,
      sourceCapabilities: session.target!.capabilities,
      currentBinding: { kind: "source", sourceId: source.sourceId },
      canUndo: session.history.canUndo,
      canRedo: session.history.canRedo,
      saveState: session.blocked
        ? "conflict"
        : session.error
          ? "error"
          : session.generation === session.savedGeneration
            ? "saved"
            : "dirty",
      error: session.error,
    });
  }

  async activateSource(sourceId: string): Promise<void> {
    if (this.retired) throw new Error("notebook.scope_changed");
    if (this.snapshot.source?.sourceId === sourceId) return;
    await this.flush();
    if (this.officeSessions?.hasSource(sourceId)) { await this.officeSessions.openSource(sourceId); return; }
    await this.officeSessions?.deactivate();
    const native = this.nativeSources.get(sourceId);
    const original = this.originalSources.get(sourceId);
    if (native) this.activateNativeSource(native.source, native.session);
    else if (original)
      this.activateOriginalSource(original.source, original.session);
    else throw new Error("notebook.source_authorization_required");
  }

  showLibrary(lease?: NotebookProjectionLease): void {
    if (this.retired || (lease && !lease.isCurrent()))
      throw new Error("notebook.projection_superseded");
    this.publish({ currentBinding: { kind: "library" } });
  }

  restoreCurrentBinding(lease?: NotebookProjectionLease): void {
    if (this.retired || (lease && !lease.isCurrent()))
      throw new Error("notebook.projection_superseded");
    this.publish({
      currentBinding: this.snapshot.source
        ? { kind: "source", sourceId: this.snapshot.source.sourceId }
        : this.snapshot.office
          ? { kind: "document", documentId: this.snapshot.office.documentId }
        : this.snapshot.doc
          ? { kind: "document", documentId: this.snapshot.doc.id }
          : { kind: "library" },
    });
  }

  async readConflictBaseline(): Promise<NotebookDocument | null> {
    if (this.retired) throw new Error("notebook.scope_changed");
    const session = this.active();
    if (!session) return null;
    if (session.target) {
      if (!session.target.readCurrent)
        throw new Error("notebook.conflict_source_read_unavailable");
      return session.target.readCurrent();
    }
    return this.repository!.load(session.document.id);
  }

  exportBytes(
    bytes: Uint8Array,
    name: string,
    mime: string,
    extension: string,
  ): Promise<"saved" | "cancelled"> {
    if (this.retired)
      return Promise.reject(new Error("notebook.scope_changed"));
    if (!this.options.exportBytes)
      return Promise.reject(new Error("notebook.export_host_unavailable"));
    return this.options.exportBytes(bytes, name, mime, extension);
  }

  retire(): void {
    this.retired = true;
    this.officeSessions?.retire();
    if (this.timer) {
      clearTimeout(this.timer);
      this.timer = null;
    }
    this.activeProjection = null;
    this.publish({ retired: true });
    // Accepted saves and recoverable sessions are not disposed by projection or identity cleanup.
  }

  private message(error: unknown): string {
    const code = (error as { code?: unknown })?.code;
    return typeof code === "string"
      ? code
      : error instanceof Error
        ? error.message
        : String(error);
  }
}

/** A view gets only projection permissions; disposing it cannot close the business session. */
export function createNotebookSourceProjection(
  session: OriginalDocumentSession,
  projectionLease: NotebookProjectionLease | null,
): OriginalDocumentSession {
  const lease = () => projectionLease;
  const writable = () => {
    const value = lease();
    if (!value || !value.isCurrent() || value.readOnly)
      throw new Error("notebook.projection_readonly");
  };
  const writeMethods = new Set([
    "replaceText",
    "save",
    "handleOfficeEvent",
    "undo",
    "redo",
    "beginComposition",
  ]);
  const readMethods = new Set([
    "getSnapshot",
    "subscribe",
    "getReader",
    "getViewState",
    "waitForComposition",
    "waitForPendingSave",
    "endComposition",
    "exportDraftBytes",
  ]);
  const rawBuffer = session.buffer;
  const buffer = rawBuffer
    ? new Proxy({} as typeof rawBuffer, {
        get(_target, key) {
          const value = Reflect.get(rawBuffer, key);
          if (typeof value !== "function") return value;
          if (["replaceText", "undo", "redo"].includes(String(key)))
            return (...args: unknown[]) => {
              writable();
              if (!session.getSnapshot().capabilities.actions.edit.enabled)
                throw new Error("notebook.source_readonly");
              return Reflect.apply(value, rawBuffer, args);
            };
          if (key === "setReadOnly")
            return (readOnly: boolean) => {
              if (!lease()?.isCurrent()) return;
              const permitted =
                !lease()?.readOnly &&
                session.getSnapshot().capabilities.actions.edit.enabled;
              return Reflect.apply(value, rawBuffer, [readOnly || !permitted]);
            };
          if (key === "setComposing")
            return (composing: boolean) => {
              if (composing) writable();
              return Reflect.apply(value, rawBuffer, [composing]);
            };
          if (key === "setSelection" || key === "setScrollPosition")
            return (...args: unknown[]) => {
              if (lease()?.isCurrent())
                return Reflect.apply(value, rawBuffer, args);
            };
          if (
            [
              "getSnapshot",
              "canUndo",
              "canRedo",
              "getSelection",
              "subscribe",
              "isComposing",
              "waitForComposition",
              "getHistoryEntryIds",
              "getScrollPosition",
            ].includes(String(key))
          )
            return value.bind(rawBuffer);
          return () => {
            throw new Error("notebook.projection_operation_unavailable");
          };
        },
      })
    : null;
  return new Proxy({} as OriginalDocumentSession, {
    get(_target, key) {
      if (key === "buffer") return buffer;
      if (key === "dispose") return async () => {};
      if (key === "updatePermissions")
        return () => {
          throw new Error("notebook.host_permissions_required");
        };
      const value = Reflect.get(session, key);
      if (typeof value !== "function") return value;
      if (key === "updateViewState")
        return (...args: unknown[]) => {
          if (lease()?.isCurrent()) return Reflect.apply(value, session, args);
        };
      if (key === "setPresentation")
        return (presentation: NotebookPresentation) => {
          if (
            !lease()?.isCurrent() ||
            (presentation !== "read" && lease()?.readOnly)
          )
            return Promise.reject(new Error("notebook.projection_readonly"));
          return Reflect.apply(value, session, [presentation]);
        };
      if (writeMethods.has(String(key)))
        return (...args: unknown[]) => {
          writable();
          return Reflect.apply(value, session, args);
        };
      if (readMethods.has(String(key))) return value.bind(session);
      return () => {
        throw new Error("notebook.projection_operation_unavailable");
      };
    },
  });
}
