import type {
  ComponentAuthorRuntimePort,
  InstanceStatusDraft,
} from "../../../../apps/yichen-desktop-ui/src/components/component-authoring-api.js";
import {
  createDemoPackage, createSession, validatePackage, restoreReadingSession,
  reduceReadingSession, getPlayerView, getSlideView, projectReadingPackage,
  type ReadingPackage, type ReadingSession, type ReaderPage, type ReadingMode, type FrozenQuestionContext, type ReadingAnswer, type QuestionTaskInput,
} from "./domain/index.js";
import type { GenerateSpec, QuestionRecord, ReaderViewAction } from "./views/contracts.js";
import type { ReaderHostPorts } from "./host-ports.js";
import { MAX_PACKAGE_BYTES } from "./limits.js";
import { validatePreparedSource, type PreparedReadingSource } from "./source-reader.js";
import type { DocumentReaderTaskSnapshot } from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/document-reader.js";
import type { ComponentWorkbenchAssetBinding } from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/llm-workbench.js";
import { bindTaskSources, defaultTaskDraft, freezeTaskDraft, validateTaskDraft } from "./task-draft.js";
import { canDisplayQuestion, compatibleQuestion, createAnswerPackage, defaultQuestionOptions, projectStoredQuestionRecords, receiveQuestionAnswer, reconcileQuestionOptions, startAnswerPresentation, validateAnswerPresentation, validateQuestionOptions, validateQuestionRecords,
  type AnswerPresentation, type QuestionOptions } from "./question-state.js";
import { appendPreparedReaderTask, createPreparedReaderTask, emptyReaderTaskOwner, interruptReaderTasks, isReaderTaskActive, isReaderTaskSettled, MAX_READER_TASK_DESCRIPTORS, MAX_UNSETTLED_READER_TASKS,
  readerOwnerWithEntries, validateReaderTaskOwner, type ManagedReaderTaskEntry, type ReaderTaskHistoryReference, type ReaderTaskOwnerState } from "./task-owner-state.js";
import type { UserDataDocumentOperationPort, UserDataDocumentStore } from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/component-user-data.js";
import { ReaderTaskDocumentRegistry } from "./task-documents.js";
import { consumeReaderQuestionTerminal, consumeReaderReadingTerminal, type ReaderConsumptionDecision, type ReaderQuestionConsumptionDecision } from "./task-consumption.js";
import type { QuestionTaskTarget } from "./domain/question-target.js";
import type { TaskTerminalBinding } from "./task-owner-state.js";
import type { TerminalDelivery } from "./domain/types.js";
import { buildQuestionTask, buildReadingTask } from "./domain/workbench.js";
import { createReadingTaskTarget } from "./domain/task-target.js";
import { createQuestionTaskTarget, validateQuestionPriorAnswerInputs } from "./domain/question-target.js";
import type { TaskIdentity } from "./domain/types.js";
import { ReaderPrivateTaskOwner } from "./private-task-owner.js";
import { loadReaderHistoryPage, persistReaderHistoryPage, prepareReaderHistoryPage, readerHistoryOutcome,
  type ReaderTaskHistoryPage, type ReaderTaskHistoryPlan, type ReaderTaskHistoryRecord } from "./task-history.js";
import { canonicalReadingJson } from "./domain/json.js";
import { createReaderCorrectionReference, loadReaderCorrectionCandidate, validateReaderCorrectionReference } from "./question-correction-reference.js";
import type { ReaderCorrectionReference, ReaderCorrectionConfirmation } from "./question-correction-reference.js";
import { ReadingChat } from "./reading-chat.js";
import { omitOptionalDeliveredReadingImages, parseDeliveredReadingImages, projectDeliveredReadingImages, type DeliveredReadingImages } from "./delivered-images.js";

export const READER_COMPONENT_ID = "yichen.research_reader";
export const SESSION_FORMAT = "application/vnd.yichen.reading-session+json;version=1";
export const RESEARCH_READER_STATE_VERSION = 3;
export const AI_UNAVAILABLE = "当前宿主没有可用的受管研读生成能力。已有阅读仍可使用；普通提问由工作台按当前状态受理。";
const PAGES: readonly ReaderPage[] = ["overview", "visual_novel", "courseware", "source", "research", "references", "questions", "settings"];

export interface ReaderSnapshot {
  loaded: boolean;
  package: ReadingPackage;
  session: ReadingSession;
  page: ReaderPage;
  busy: boolean;
  error: string | null;
  dirty: boolean;
  questions: readonly QuestionRecord[];
  questionDraft: string;
  questionOptions: QuestionOptions;
  selectedQuestionId: string | null;
  answerPresentation: AnswerPresentation | null;
  taskDraft: GenerateSpec;
  selectedEvidence: string | null;
  preparedSource: PreparedReadingSource | null;
  preparedSourceBinding: ComponentWorkbenchAssetBinding | null;
  sourceProgress: DocumentReaderTaskSnapshot | null;
  storageState: "saved" | "pending" | "failed";
  lastExportPath: string | null;
  taskOwner: ReaderTaskOwnerState;
  deliveredImages: DeliveredReadingImages;
}
export interface ReaderOwnerCommit {
  stateRevision: number;
  changeVersion: number;
  bodySha256: string;
  bytes: Uint8Array;
}
export interface ReaderTerminalCommit<T extends ReaderConsumptionDecision> { commit: ReaderOwnerCommit; decision: T }
export interface ReaderOwnerCommitOptions {
  grantedPort?: UserDataDocumentOperationPort;
  afterReadback?: (commit: ReaderOwnerCommit, operation: UserDataDocumentStore) => Promise<void>;
  deliveredImages?: DeliveredReadingImages;
}
export interface ReaderOwnerQueue {
  snapshot(): ReaderSnapshot;
  commit(update: (owner: ReaderTaskOwnerState) => ReaderTaskOwnerState, options?: ReaderOwnerCommitOptions): Promise<ReaderOwnerCommit>;
  reading(requestRef: string, binding: TaskTerminalBinding, delivery: TerminalDelivery, options?: ReaderOwnerCommitOptions): Promise<ReaderTerminalCommit<ReaderConsumptionDecision>>;
  question(requestRef: string, binding: TaskTerminalBinding, target: QuestionTaskTarget, options?: ReaderOwnerCommitOptions): Promise<ReaderTerminalCommit<ReaderQuestionConsumptionDecision>>;
}

export function defaultGenerateSpec(mode: ReadingMode = "academic"): GenerateSpec {
  return defaultTaskDraft(mode);
}

export function readerTaskSources(state: Pick<ReaderSnapshot, "preparedSource" | "loaded" | "package" | "session">) {
  return state.preparedSource ? [state.preparedSource.source] : state.loaded ? projectReadingPackage(state.package, state.session).sources : [];
}

export function serializeReaderState(state: ReaderSnapshot): Uint8Array {
  return new TextEncoder().encode(JSON.stringify({
    format: "research-reader-state", version: RESEARCH_READER_STATE_VERSION,
    reading: state.loaded ? { format: "reading-session-v1", package: state.package, session: state.session, page: state.page,
      ...(Object.keys(state.deliveredImages).length ? { deliveredImages: state.deliveredImages } : {}) } : null,
    questionDraft: state.questionDraft, taskDraft: state.taskDraft, selectedEvidence: state.selectedEvidence,
    preparedSource: state.preparedSource, questionOptions: state.questionOptions, questions: projectStoredQuestionRecords(state.questions), selectedQuestionId: state.selectedQuestionId, answerPresentation: state.answerPresentation,
    taskOwner: state.taskOwner,
  }));
}

export function parseReaderState(bytes: Uint8Array, initial: ReaderSnapshot): ReaderSnapshot {
  const text = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  const saved: unknown = JSON.parse(text);
  // Our internal writer emits compact JSON. A parser round-trip rejects duplicate/aliased keys without a second JSON parser.
  if (JSON.stringify(saved) !== text) throw new Error("reader.store.noncanonical_state");
  if (!record(saved) || saved.format !== "research-reader-state" || saved.version !== RESEARCH_READER_STATE_VERSION ||
    Object.keys(saved).sort().join(",") !== "answerPresentation,format,preparedSource,questionDraft,questionOptions,questions,reading,selectedEvidence,selectedQuestionId,taskDraft,taskOwner,version" ||
    typeof saved.questionDraft !== "string" || Array.from(saved.questionDraft).length > 6_000 ||
    (saved.selectedEvidence !== null && (typeof saved.selectedEvidence !== "string" || saved.selectedEvidence.length > 128))) throw new Error("reader.store.invalid_state");
  const draft = validateTaskDraft(saved.taskDraft);
  const reading = saved.reading === null ? null : parseReadingFile(JSON.stringify(saved.reading));
  const questions = validateQuestionRecords(saved.questions, reading?.package ?? null);
  const options = validateQuestionOptions(saved.questionOptions);
  if (!reading && (options.selectedSpanRefs.length || options.selectedPriorAnswerRefs.length || questions.length)) throw new Error("reader.store.invalid_question_scope");
  const selectedQuestionId = saved.selectedQuestionId;
  if (selectedQuestionId !== null && (typeof selectedQuestionId !== "string" || !questions.some(entry => entry.id === selectedQuestionId))) throw new Error("reader.store.invalid_question_selection");
  const answerPresentation = reading ? validateAnswerPresentation(saved.answerPresentation, questions, reading.package, reading.session) : saved.answerPresentation === null ? null : undefined;
  if (answerPresentation === undefined || answerPresentation && answerPresentation.questionId !== selectedQuestionId) throw new Error("reader.store.invalid_answer_presentation");
  const restored = { ...initial, ...(reading ?? {}), loaded: reading !== null, questionDraft: saved.questionDraft, taskDraft: draft, questions,
    questionOptions: options, selectedQuestionId, answerPresentation,
    selectedEvidence: saved.selectedEvidence, preparedSource: saved.preparedSource === null ? null : validatePreparedSource(saved.preparedSource),
    preparedSourceBinding: null, lastExportPath: null,
    taskOwner: validateReaderTaskOwner(saved.taskOwner, initial.taskOwner.ownerInstanceId),
    deliveredImages: reading?.deliveredImages ?? {}, dirty: false, storageState: "saved" as const };
  for (const question of questions) if (question.correctionReference) {
    const entry = restored.taskOwner.entries.find(task => task.requestRef === question.id);
    if (!entry) throw new Error("reader.correction.owner_entry_required");
    validateReaderCorrectionReference(question.correctionReference, question.context, question.answer, entry);
  }
  const bound = bindTaskSources(draft, readerTaskSources(restored));
  if (bound !== draft) throw new Error("reader.store.invalid_draft_scope");
  if (reading && JSON.stringify(reconcileQuestionOptions(options, reading.package, reading.session, questions)) !== JSON.stringify(options)) throw new Error("reader.store.invalid_question_scope");
  return { ...restored, taskDraft: bound, questionOptions: options };
}

function record(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

export function parseReadingFile(text: string): Pick<ReaderSnapshot, "package" | "session" | "page"> & Partial<Pick<ReaderSnapshot, "deliveredImages">> {
  if (new TextEncoder().encode(text).byteLength > MAX_PACKAGE_BYTES) throw new Error("reader.import.too_large");
  const parsed: unknown = JSON.parse(text);
  const saved = record(parsed) && parsed.format === "reading-session-v1" ? parsed : null;
  if (saved && Object.keys(saved).some((key) => !["format", "package", "session", "page", "deliveredImages"].includes(key))) {
    throw new Error("reader.import.unknown_session_field");
  }
  const candidate = saved ? saved.package : parsed;
  const result = validatePackage(candidate);
  if (!result.valid) throw new Error(`reader.import.invalid:${result.issues[0]?.code ?? "schema"}`);
  const pkg = candidate as ReadingPackage;
  const deliveredImages = parseDeliveredReadingImages(saved?.deliveredImages, pkg);
  return {
    package: pkg,
    session: saved ? restoreReadingSession(pkg, saved.session) : createSession(pkg),
    page: saved && typeof saved.page === "string" && PAGES.includes(saved.page as ReaderPage) ? saved.page as ReaderPage : "overview",
    ...(saved && Object.hasOwn(saved, "deliveredImages") ? { deliveredImages } : {}),
  };
}

export function serializeReadingFile(state: Pick<ReaderSnapshot, "package" | "session" | "page"> & Partial<Pick<ReaderSnapshot, "deliveredImages">>): string {
  return JSON.stringify({ format: "reading-session-v1", package: state.package, session: state.session, page: state.page,
    ...(state.deliveredImages && Object.keys(state.deliveredImages).length ? { deliveredImages: state.deliveredImages } : {}) });
}

export function readerStatus(state: ReaderSnapshot): InstanceStatusDraft {
  const percent = state.loaded ? Math.min(100, Math.round(state.session.readSceneIds.length / Math.max(1, state.package.scenes.length) * 100)) : 0;
  const title = state.loaded ? safeStatusTitle(projectReadingPackage(state.package, state.session).meta.title) : "研读剧场";
  const fields: Record<string, string | number | boolean> = {
    active_surface_id: "yichen.research_reader.surface.main",
    mode: state.package.meta.mode, page: state.page,
    progress_percent: percent, synthetic: state.loaded && state.package.meta.synthetic,
  };
  return {
    title, summary: `阅读进度 ${percent}%`, dirty: state.dirty,
    current_object_ref: null, selection_ref: null,
    safe_fields: Object.entries(fields).map(([key, value]) => ({
      key: `${READER_COMPONENT_ID}.${key}`,
      value: typeof value === "number" ? { type: "integer" as const, value }
        : typeof value === "boolean" ? { type: "boolean" as const, value }
          : { type: "string" as const, value },
    })),
    available_commands: [],
  };
}

export function safeStatusTitle(value: string): string {
  const clean = value.trim().replace(/[\u0000-\u001f\u007f-\u009f]/gu, " ");
  const lower = clean.toLowerCase();
  if (!clean || /^(?:\/|~\/|\\\\)|:[\\/]|\.\.[\\/]/u.test(clean)
    || ["file://", "password=", "secret=", "token=", "api_key=", "apikey=", "-----begin private key-----"].some((marker) => lower.includes(marker))) return "研读剧场";
  let title = "";
  let bytes = 0;
  const encoder = new TextEncoder();
  for (const character of clean) {
    bytes += encoder.encode(character).length;
    if (bytes > 256) break;
    title += character;
  }
  return title.trim() || "研读剧场";
}

export class ResearchReaderController {
  private state: ReaderSnapshot;
  private readonly listeners = new Set<() => void>();
  private initialized: Promise<void> | null = null;
  private disposed = false;
  private suspended = false;
  private runtimeRevision = 0;
  private contentRevision = 0;
  private statusTimer: ReturnType<ReaderHostPorts["schedule"]> | null = null;
  private playTimer: ReturnType<ReaderHostPorts["schedule"]> | null = null;
  private statusTail: Promise<void> = Promise.resolve();
  private operation: Promise<void> | null = null;
  private handoffUnsubscribe: (() => void) | null = null;
  private persistenceTimer: ReturnType<ReaderHostPorts["schedule"]> | null = null;
  private persistenceTail: Promise<void> = Promise.resolve();
  private storeRevision = 0;
  private changeVersion = 0;
  private persistedVersion = 0;
  private sourceAbort: AbortController | null = null;
  private projectionGeneration = 0;
  private taskDocuments: ReaderTaskDocumentRegistry | null = null;
  private taskPreparationTail: Promise<void> = Promise.resolve();
  private readonly submitting = new Set<"reading" | "question">();
  private privateTasks: ReaderPrivateTaskOwner | null = null;
  private pendingPublication: { kind: "history" | "correction"; plan: ReaderTaskHistoryPlan | null; candidate: ReaderSnapshot; bytes: Uint8Array; expectedRevision: number; changeVersion: number } | null = null;

  readonly chat: ReadingChat;
  private workbenchReady: boolean | null = null;
  private readinessUnsubscribe: (() => void) | null = null;
  private readinessStarted = false;
  constructor(private readonly runtime: ComponentAuthorRuntimePort, private readonly host: ReaderHostPorts) {
    this.chat = new ReadingChat(host.workbench, host.requestId, () => new Promise(resolve => host.schedule(resolve, 1500)), host.readTaskImage, host.saveTaskImage);
    const pkg = createDemoPackage("academic");
    this.state = { loaded: false, package: pkg, session: createSession(pkg), page: "overview", busy: false, error: null, dirty: false, questions: [],
      questionDraft: "", questionOptions: defaultQuestionOptions(), selectedQuestionId: null, answerPresentation: null,
      taskDraft: defaultGenerateSpec(), selectedEvidence: null, preparedSource: null, preparedSourceBinding: null, sourceProgress: null, storageState: "saved", lastExportPath: null,
      taskOwner: emptyReaderTaskOwner(runtime.instanceId), deliveredImages: {} };
  }

  getSnapshot = (): ReaderSnapshot => this.state;
  renderFormula = (source: string, displayMode?: boolean) => this.host.renderFormula?.(source, displayMode) ?? null;
  renderImage = (source: string, alt: string, className?: string) => this.host.renderImage?.(source, alt, className) ?? null;
  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };

  initialize(): Promise<void> {
    if (!this.readinessStarted) {
      this.readinessStarted = true;
      void this.host.workbench.subscribeReadiness?.(edge => {
        if (this.disposed || !edge.sourceCurrent) return;
        this.workbenchReady = edge.available;
        this.state = { ...this.state };
        this.emit();
      }).then(unsubscribe => { if (this.disposed) unsubscribe(); else this.readinessUnsubscribe = unsubscribe; }).catch(() => this.diagnostic("readiness_unavailable"));
    }
    this.initialized ??= this.load();
    return this.initialized;
  }

  taskDocumentRegistry(): ReaderTaskDocumentRegistry {
    if (!this.host.documents) throw new Error("reader.task.document_host_unavailable");
    this.taskDocuments ??= new ReaderTaskDocumentRegistry(this.host.documents, this.runtime.instanceId);
    return this.taskDocuments;
  }

  isProjectionActive(): boolean { return !this.disposed && !this.suspended; }
  aiAvailability() {
    const available = this.host.workbench.privateTools !== undefined && this.workbenchReady !== false;
    return { generation: available, questions: true, reason: available ? null : AI_UNAVAILABLE };
  }

  askOrdinary = (question: string): Promise<void> => {
    if (!this.state.loaded || this.disposed) return Promise.resolve();
    const p = projectReadingPackage(this.state.package, this.state.session);
    const player = getPlayerView(this.state.package, this.state.session);
    const scene = p.scenes.find(value => value.id === player.scene?.id);
    const slide = p.slides.find(value => value.id === this.state.session.slideId);
    const blocks = this.state.page === "courseware" ? getSlideView(this.state.package, this.state.session).visibleBody : player.beat?.body ?? [];
    const pageContent = this.state.page === "research" ? { studies: p.studies.slice(0, 3), mode: p.modeDetails.slice(0, 2) }
      : this.state.page === "references" ? p.references.slice(0, 8) : this.state.page === "overview" ? p.meta.overview : { title: scene?.title ?? slide?.title, blocks };
    const current = JSON.stringify(pageContent).slice(0, 12000);
    const unitId = this.state.page === "courseware" ? slide?.unitId : scene?.unitId;
    return this.chat.ask(question, { title: p.meta.title, mode: p.meta.mode, page: this.state.page,
      current_page: this.state.page === "source" ? p.sources.slice(0, 2).flatMap(source => source.blocks.slice(0, 8).map(block => JSON.stringify(block).slice(0, 1000))) : [current],
      unit: JSON.stringify(p.units.find(unit => unit.id === unitId) ?? null).slice(0, 1500),
      related_context: p.knowledge.filter(item => item.unitIds.includes(unitId ?? "")).slice(0, 6).map(item => JSON.stringify(item).slice(0, 1000)),
      disclosure_boundary: this.state.session.revealBoundary });
  };

  exportCourseware = (): Promise<void> => this.runFileOperation(async () => {
    if (!this.host.saveCourseware) throw new Error("reader.export.pptx_unavailable");
    const result = await this.host.saveCourseware(projectReadingPackage(this.state.package, this.state.session), this.state.deliveredImages);
    if (result) this.replace({ ...this.state, lastExportPath: result.relativePath }, false);
  });

  private managedTasks(): ReaderPrivateTaskOwner {
    if (!this.host.documents) throw new Error("reader.task.document_host_unavailable");
    this.privateTasks ??= new ReaderPrivateTaskOwner(this, this.host, this.host.documents);
    return this.privateTasks;
  }

  submitPreparedTask(requestRef: string): Promise<void> { return this.managedTasks().startPrepared(requestRef); }
  recoverManagedTasks(): Promise<void> { return this.managedTasks().recover(); }
  cancelManagedTask(requestRef: string): Promise<void> { return this.managedTasks().cancel(requestRef); }
  interruptByWorkbenchRestart(evidence: "llm.workbench.task_interrupted_by_restart"): Promise<void> {
    if (evidence !== "llm.workbench.task_interrupted_by_restart") return Promise.reject(new Error("reader.task.restart_evidence_required"));
    return this.managedTasks().interruptByWorkbenchRestart();
  }

  runTaskOwnerQueue<T>(work: (owner: ReaderOwnerQueue) => Promise<T>): Promise<T> {
    return this.enqueueOwner(async () => {
      let accepting = true, failed = false;
      let firstFailure: unknown;
      let tail: Promise<void> = Promise.resolve();
      const run = <R>(operation: () => Promise<R>): Promise<R> => {
        if (!accepting) return Promise.reject(new Error("reader.task.owner_queue_closed"));
        const next = tail.then(operation);
        tail = next.then(() => undefined, cause => { if (!failed) firstFailure = cause; failed = true; });
        return next;
      };
      const owner: ReaderOwnerQueue = Object.freeze({
        snapshot: () => { if (!accepting) throw new Error("reader.task.owner_queue_closed"); return this.state; },
        commit: (update: (value: ReaderTaskOwnerState) => ReaderTaskOwnerState, options?: ReaderOwnerCommitOptions) => run(() => this.commitOwnerMutationNow(state => ({ ...state,
          taskOwner: validateReaderTaskOwner(update(state.taskOwner), this.runtime.instanceId) }), options?.grantedPort, options?.afterReadback)),
        reading: (requestRef: string, binding: TaskTerminalBinding, delivery: TerminalDelivery, options?: ReaderOwnerCommitOptions) => run(() => this.commitReadingTerminalNow(requestRef, binding, delivery, options)),
        question: (requestRef: string, binding: TaskTerminalBinding, target: QuestionTaskTarget, options?: ReaderOwnerCommitOptions) => run(() => this.commitQuestionTerminalNow(requestRef, binding, target, options)),
      });
      let result: T;
      try { result = await work(owner); }
      finally { accepting = false; await tail; }
      if (failed) throw firstFailure;
      return result;
    });
  }

  private async load(): Promise<void> {
    const entry = await this.runtime.getStatus();
    if (entry.instance.owner_id !== READER_COMPONENT_ID || entry.instance.instance_id !== this.runtime.instanceId) {
      throw new Error("reader.runtime.scope_mismatch");
    }
    this.runtimeRevision = entry.instance.revision;
    const persisted = await this.host.store.load();
    if (persisted.bytes !== null) this.state = parseReaderState(persisted.bytes, this.state);
    this.storeRevision = persisted.revision;
    // A new service has no in-process task handles. Stored work is history, never a restart instruction.
    const interrupted = this.state.taskOwner.entries.some(value => value.interruption === null && !isReaderTaskSettled(value));
    if (interrupted) {
      this.state = { ...this.state, taskOwner: interruptReaderTasks(this.state.taskOwner, "application_restart") };
      this.changeVersion += 1;
    }
    if (persisted.recovered) this.state = { ...this.state, error: "实例暂存头损坏，已保留并打开较早的有效现场。请先导出阅读包；不会自动覆盖损坏记录。", storageState: "failed" };
    const current = await this.runtime.getContent();
    if (this.disposed) return;
    const snapshot = current.snapshot;
    if (snapshot) {
      if (snapshot.component_id !== READER_COMPONENT_ID || snapshot.instance_id !== this.runtime.instanceId) {
        throw new Error("reader.content.scope_mismatch");
      }
      this.contentRevision = snapshot.revision;
      if (persisted.bytes === null && snapshot.document.format_id === SESSION_FORMAT) {
        try {
          this.state = { ...this.state, ...parseReadingFile(snapshot.document.text), loaded: true, dirty: entry.status?.dirty ?? true };
        } catch {
          this.state = { ...this.state, error: "视窗缓存未通过校验。请重新导入有效存档。" };
        }
      }
    }
    this.handoffUnsubscribe = this.runtime.registerProjectionHandoff(async (context) => {
      // A user-controlled picker may stay open beyond the host's handoff budget.
      if (this.operation || this.state.busy) throw new Error("reader.handoff.file_operation_in_progress");
      const wasSuspended = this.suspended;
      const generation = this.projectionGeneration;
      this.suspended = true;
      this.stopTimers();
      try {
        await this.flushPersistent();
        await this.flushStatus();
        if (context.reason !== "instance_destroy" && this.state.loaded) await this.flushContent();
        // Continuing handoffs may retain the renderer, so no new projection effect will resume it.
        if (context.executionDisposition === "continue" && context.resourceDisposition !== "release"
          && !this.disposed && this.projectionGeneration === generation) {
          this.suspended = wasSuspended;
          this.schedulePlay();
        }
      } catch (error) {
        if (!this.disposed && this.projectionGeneration === generation) {
          this.suspended = wasSuspended;
          this.state = { ...this.state, error: "视窗交接未完成，原内容仍保留。可以继续阅读或导出存档。" };
          this.emit();
          this.schedulePlay();
        }
        throw error;
      }
    });
    this.emit();
    if (persisted.bytes === null && this.state.loaded) this.changeVersion += 1;
    if (!persisted.recovered && this.changeVersion > this.persistedVersion) await this.flushPersistent();
    await this.flushStatus();
  }

  resumeProjection(): () => void {
    if (this.disposed) return () => {};
    const generation = ++this.projectionGeneration;
    this.suspended = false;
    this.schedulePlay();
    if (this.privateTasks) void this.privateTasks.recover().catch(() => this.diagnostic("task_live_observation_unresolved"));
    return () => { if (this.projectionGeneration === generation) this.pauseProjection(); };
  }

  pauseProjection(): void {
    this.projectionGeneration += 1;
    this.suspended = true;
    this.stopTimers();
  }

  navigate = (page: ReaderPage): void => {
    if (this.disposed || this.suspended || !this.state.loaded || !PAGES.includes(page)) return;
    const presentation = this.state.page;
    const questionOptions = page === "questions" && ["visual_novel", "courseware", "source", "research"].includes(presentation)
      ? { ...this.state.questionOptions, presentation: presentation as QuestionOptions["presentation"] } : this.state.questionOptions;
    this.replace({ ...this.state, page, questionOptions });
  };

  act = (action: ReaderViewAction): void => {
    if (!this.acceptsInteraction() || !this.state.loaded) return;
    const next = reduceReadingSession(this.state.package, this.state.session, action);
    if (next.changed) {
      const state = { ...this.state, session: next.session, dirty: true, error: null };
      this.replace({ ...state, taskDraft: bindTaskSources(state.taskDraft, readerTaskSources(state)), questionOptions: reconcileQuestionOptions(state.questionOptions, state.package, state.session, state.questions) });
    }
    else if (next.reason) this.replace({ ...this.state, error: next.reason });
  };

  useDemo = (mode: ReadingMode): Promise<void> => this.runFileOperation(async () => {
    await this.flushPersistent();
    if (!this.mayReplacePackage()) return;
    const pkg = createDemoPackage(mode);
    this.replacePackage({ package: pkg, session: createSession(pkg), page: "overview" });
    await this.flushPersistent();
  });

  importPackage = (): Promise<void> => this.runFileOperation(async () => {
    await this.flushPersistent();
    if (!this.mayReplacePackage()) return;
    const text = await this.host.openPackage();
    if (text === null || this.disposed) return;
    const data = parseReadingFile(text);
    if (new TextEncoder().encode(serializeReadingFile(data)).byteLength > MAX_PACKAGE_BYTES) throw new Error("reader.import.too_large");
    this.replacePackage(data);
    await this.flushPersistent();
  });

  exportPackage = (): Promise<void> => this.runFileOperation(async () => {
    if (!this.state.loaded) throw new Error("reader.export.no_package");
    const state = this.state;
    const saved = await this.host.savePackage(serializeReadingFile(state));
    if (saved && !this.disposed) this.replace({ ...this.state, error: null, lastExportPath: saved.relativePath }, false);
  });

  generate = (spec: GenerateSpec): Promise<void> => this.submitIntent("reading", () => {
    this.setTaskDraft(spec);
    return this.prepareReadingTask();
  });

  ask = (question: string): Promise<void> => this.submitIntent("question", () => {
    this.setQuestionDraft(question);
    return this.prepareQuestionTask();
  });

  private async submitIntent(kind: "reading" | "question", prepare: () => Promise<ManagedReaderTaskEntry>): Promise<void> {
    if (!this.aiAvailability().generation) { if (!this.disposed) this.replace({ ...this.state, error: AI_UNAVAILABLE }, false); return; }
    if (this.submitting.has(kind)) throw new Error("reader.task.already_submitting");
    if (!this.acceptsInteraction()) throw new Error("reader.task.owner_inactive");
    this.submitting.add(kind);
    try {
      const prepared = await prepare();
      await this.submitPreparedTask(prepared.requestRef);
    } finally {
      this.submitting.delete(kind);
    }
  }

  readingDraftInput(grants: { externalResearch: boolean } = { externalResearch: false }) {
    return freezeTaskDraft(this.state.taskDraft, readerTaskSources(this.state), grants);
  }

  async prepareReadingTask(): Promise<ManagedReaderTaskEntry> {
    // Queue durable writes, not a deferred read of the next form or package.
    const sources = structuredClone(readerTaskSources(this.state));
    const frozen = freezeTaskDraft(this.state.taskDraft, sources);
    const active = this.state.loaded ? { id: this.state.package.meta.id, revision: this.state.package.meta.revision } : null;
    return this.enqueueTaskPreparation(async () => {
      const { identity, namespace, cancelIdempotencyKey } = this.newTaskIdentity("reading", active?.revision ?? null);
      const input = { ...frozen, identity, assetBindings: [] };
      const candidate = { packageId: active?.id ?? `reading.package:${namespace.slice(13)}`, packageRevision: active ? active.revision + 1 : 1 };
      const target = createReadingTaskTarget(input, sources, candidate);
      const request = buildReadingTask(input);
      const created = await this.taskDocumentRegistry().createTarget(namespace, identity, target);
      const entry = createPreparedReaderTask({ identity, kind: "reading", targetNamespace: namespace, sourceVersions: frozen.sourceVersions, request,
        inputSha256: created.binding.inputSha256, targetBindingSha256: created.bindingSha256, baseline: null, cancelIdempotencyKey });
      await this.commitTaskOwner(owner => appendPreparedReaderTask(owner, entry));
      return this.state.taskOwner.entries.find(value => value.requestRef === entry.requestRef)!;
    });
  }

  async prepareQuestionTask(): Promise<ManagedReaderTaskEntry> {
    const frozen = this.questionDraftInput();
    const questions = this.state.questions;
    return this.enqueueTaskPreparation(async () => {
      const { identity, namespace, cancelIdempotencyKey } = this.newTaskIdentity("question", frozen.package.meta.revision);
      const built = buildQuestionTask({ ...frozen, identity, assetBindings: [] });
      const selected = questions.flatMap(value => value.answer && built.snapshot.selectedPriorAnswerRefs.includes(value.answer.id)
        ? [{ question: value.context, answer: value.answer }] : []);
      const prior = validateQuestionPriorAnswerInputs(built.snapshot, frozen.package, selected);
      const target = createQuestionTaskTarget(built.snapshot, frozen.package, prior.map(value => value.answer));
      const registry = this.taskDocumentRegistry();
      const baseline = await registry.createBaseline(`reading-base-${namespace.slice(13)}`, frozen.package);
      const created = await registry.createTarget(namespace, identity, target, baseline, prior);
      const entry = createPreparedReaderTask({ identity, kind: "question", targetNamespace: namespace, sourceVersions: built.snapshot.sourceVersions, request: built.request,
        inputSha256: created.binding.inputSha256, targetBindingSha256: created.bindingSha256, baseline, cancelIdempotencyKey });
      await this.commitTaskOwner(owner => appendPreparedReaderTask(owner, entry));
      return this.state.taskOwner.entries.find(value => value.requestRef === entry.requestRef)!;
    });
  }

  private enqueueTaskPreparation<T>(work: () => Promise<T>): Promise<T> {
    const next = this.taskPreparationTail.then(async () => {
      await this.initialize();
      if (this.disposed || this.suspended || this.state.busy) throw new Error("reader.task.owner_inactive");
      if (this.pendingPublication || this.state.taskOwner.entries.length >= 48 || this.state.questions.length >= 28
        || new TextEncoder().encode(canonicalReadingJson(this.state.taskOwner)).byteLength >= 1024 * 1024) await this.archiveTaskHistory();
      if (this.state.taskOwner.entries.length >= MAX_READER_TASK_DESCRIPTORS) throw new Error("reader.task_owner.history_limit");
      if (this.state.taskOwner.entries.filter(isReaderTaskActive).length >= MAX_UNSETTLED_READER_TASKS) throw new Error("reader.task_owner.pending_limit");
      return work();
    });
    this.taskPreparationTail = next.then(() => undefined, () => undefined);
    return next;
  }

  private newTaskIdentity(kind: "reading" | "question", expectedHeadRevision: number | null): { identity: TaskIdentity; namespace: string; cancelIdempotencyKey: string } {
    const token = this.host.requestId();
    if (!/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/u.test(token)) throw new Error("reader.task.host_request_id_invalid");
    return { namespace: `reading-task-${token}`, cancelIdempotencyKey: `${kind}.cancel:${token}`, identity: {
      requestRef: `${kind}.request:${token}`, idempotencyKey: `${kind}.submit:${token}`, targetRef: `${kind}.target:${token}`,
      targetRevision: 1, scopeRef: `${kind}.scope:${token}`, publicationIntentRef: `${kind}.intent:${token}`,
      expectedHeadRevision,
    } };
  }

  archiveTaskHistory = (): Promise<number> => this.enqueueOwner(async () => {
    if (this.pendingPublication) return this.finishPublicationNow();
    if (this.disposed || this.suspended || this.state.busy) throw new Error("reader.history.owner_inactive");
    const eligible = new Set(this.state.taskOwner.entries.filter(entry => readerHistoryOutcome(entry) !== null && !this.privateTasks?.ownsTask(entry.requestRef)).map(entry => entry.requestRef));
    const protectedAnswers = new Set(this.state.questionOptions.selectedPriorAnswerRefs);
    for (const entry of this.state.taskOwner.entries.filter(value => value.interruption === null && !isReaderTaskSettled(value))) {
      const frozen = entry.requestSnapshot.context.frozen_context;
      if (record(frozen) && Array.isArray(frozen.selected_prior_answer_refs)) for (const value of frozen.selected_prior_answer_refs) if (typeof value === "string") protectedAnswers.add(value);
    }
    for (const question of this.state.questions) if (question.id === this.state.selectedQuestionId || question.id === this.state.answerPresentation?.questionId
      || question.answer && protectedAnswers.has(question.answer.id)) eligible.delete(question.id);
    let changed = true;
    while (changed) {
      changed = false;
      const retainedPrior = new Set(this.state.questions.filter(question => !eligible.has(question.id)).flatMap(question => question.context.selectedPriorAnswerRefs));
      for (const question of this.state.questions) if (eligible.has(question.id) && question.answer && retainedPrior.has(question.answer.id)) {
        eligible.delete(question.id); changed = true;
      }
    }
    const records: ReaderTaskHistoryRecord[] = this.state.taskOwner.entries.filter(entry => eligible.has(entry.requestRef)).map(entry => ({ entry,
      question: projectStoredQuestionRecords(this.state.questions.filter(question => question.id === entry.requestRef))[0] ?? null, outcome: readerHistoryOutcome(entry)! }));
    if (!records.length) return 0;
    if (!this.host.documents) throw new Error("reader.task.document_host_unavailable");
    this.replace({ ...this.state, busy: true }, false);
    try {
      const plan = await prepareReaderHistoryPage(this.state.taskOwner, this.host.requestId(), records, this.host.documents);
      const entries = this.state.taskOwner.entries.filter(entry => !eligible.has(entry.requestRef));
      const owner = readerOwnerWithEntries({ ...this.state.taskOwner, history: plan.reference }, entries);
      const candidate = { ...this.state, taskOwner: owner, questions: this.state.questions.filter(question => !eligible.has(question.id)) };
      // Pin this exact page and body until publication is known; never rebase an unknown shrink.
      this.pendingPublication = { kind: "history", plan, candidate, bytes: serializeReaderState(candidate), expectedRevision: this.storeRevision, changeVersion: this.changeVersion + 1 };
      return await this.finishPublicationNow();
    } finally { if (!this.disposed) this.replace({ ...this.state, busy: false }, false); }
  });

  loadTaskHistoryPage = async (reference: ReaderTaskHistoryReference | null = this.state.taskOwner.history): Promise<ReaderTaskHistoryPage | null> => {
    await this.initialize();
    if (!reference) return null;
    if (!this.host.documents || reference.ownerInstanceId !== this.state.taskOwner.ownerInstanceId) throw new Error("reader.history.owner_mismatch");
    return loadReaderHistoryPage(reference, this.taskDocumentRegistry(), this.host.documents);
  };

  private async finishPublicationNow(): Promise<number> {
    const pending = this.pendingPublication;
    if (!pending) return 0;
    if (!this.host.documents || this.disposed) throw new Error("reader.history.owner_inactive");
    try {
      if (pending.plan) await persistReaderHistoryPage(pending.plan, this.taskDocumentRegistry(), this.host.documents);
      const saved = await this.host.store.save(pending.expectedRevision, pending.bytes), actual = await this.host.store.load();
      if (saved.recovered || actual.recovered || saved.revision !== actual.revision || actual.bytes === null
        || actual.bytes.byteLength !== pending.bytes.byteLength || actual.bytes.some((byte, index) => byte !== pending.bytes.at(index))) throw new Error("reader.history.index_unconfirmed");
      this.storeRevision = actual.revision;
      this.changeVersion = pending.changeVersion;
      this.persistedVersion = pending.changeVersion;
      this.state = { ...pending.candidate, busy: false, dirty: false, storageState: "saved", error: null };
      this.pendingPublication = null;
      this.emit();
      return pending.plan?.reference.entryCount ?? 0;
    } catch (cause) {
      this.state = { ...this.state, busy: false, storageState: "failed", error: pending.kind === "history" ? "历史归档尚未确认，原索引和全部任务材料均保留。请重试现场暂存。" : "纠错采纳尚未确认，原阅读包仍保留。请重试现场暂存。" };
      this.emit();
      throw cause;
    }
  }

  questionDraftInput(): Omit<QuestionTaskInput, "identity" | "assetBindings"> {
    if (!this.state.loaded || !this.state.questionDraft.trim()) throw new Error("reader.question.draft_required");
    const options = reconcileQuestionOptions(this.state.questionOptions, this.state.package, this.state.session, this.state.questions);
    const draft = this.state.taskDraft;
    return structuredClone({ package: this.state.package, session: this.state.session, question: this.state.questionDraft.trim(),
      selectedSpanRefs: options.selectedSpanRefs, includeCurrentContext: options.includeCurrentContext, depth: options.depth,
      selectedPriorAnswerRefs: options.selectedPriorAnswerRefs, outputTargets: options.outputTargets, presentation: options.presentation,
      profile: { level: draft.level, priorKnowledge: [...new Set(draft.priorKnowledge.map(value => value.trim()).filter(Boolean))], mathLevel: draft.mathLevel, language: draft.language, goal: draft.goal } });
  }

  setQuestionDraft = (questionDraft: string): void => {
    if (this.acceptsInteraction() && Array.from(questionDraft).length <= 6_000) this.replace({ ...this.state, questionDraft });
  };
  setTaskDraft = (taskDraft: GenerateSpec): void => {
    if (this.acceptsInteraction()) this.replace({ ...this.state, taskDraft: bindTaskSources(validateTaskDraft(taskDraft), readerTaskSources(this.state)) });
  };
  setQuestionOptions = (questionOptions: QuestionOptions): void => {
    if (this.acceptsInteraction()) this.replace({ ...this.state, questionOptions: reconcileQuestionOptions(validateQuestionOptions(questionOptions), this.state.package, this.state.session, this.state.questions) });
  };
  acceptQuestionAnswer = (context: FrozenQuestionContext, answer: ReadingAnswer): void => {
    if (this.disposed || !this.state.loaded) throw new Error("reader.question.no_baseline");
    const questions = receiveQuestionAnswer(this.state.questions, context, answer, this.state.package);
    if (questions.length === this.state.questions.length) return;
    this.replace({ ...this.state, questions, selectedQuestionId: context.requestRef, answerPresentation: null });
  };
  commitQuestionAnswer = (context: FrozenQuestionContext, answer: ReadingAnswer,
    updateOwner: (owner: ReaderTaskOwnerState) => ReaderTaskOwnerState = owner => owner,
    grantedPort?: UserDataDocumentOperationPort): Promise<ReaderOwnerCommit> => this.commitOwnerMutation(state => {
      if (!state.loaded) throw new Error("reader.question.no_baseline");
      const questions = receiveQuestionAnswer(state.questions, context, answer, state.package);
      return { ...state, questions, selectedQuestionId: context.requestRef, answerPresentation: null,
        taskOwner: validateReaderTaskOwner(updateOwner(state.taskOwner), this.runtime.instanceId) };
    }, grantedPort);

  commitTaskOwner = (updateOwner: (owner: ReaderTaskOwnerState) => ReaderTaskOwnerState,
    grantedPort?: UserDataDocumentOperationPort): Promise<ReaderOwnerCommit> => this.commitOwnerMutation(state => ({
      ...state, taskOwner: validateReaderTaskOwner(updateOwner(state.taskOwner), this.runtime.instanceId),
    }), grantedPort);

  commitReadingResult = (pkg: ReadingPackage, expectedHead: { packageId: string; revision: number } | null,
    updateOwner: (owner: ReaderTaskOwnerState) => ReaderTaskOwnerState,
    grantedPort?: UserDataDocumentOperationPort): Promise<ReaderOwnerCommit> => this.commitOwnerMutation(state => {
      if (state.loaded ? expectedHead === null || expectedHead.packageId !== state.package.meta.id || expectedHead.revision !== state.package.meta.revision : expectedHead !== null) throw new Error("reader.task.head_conflict");
      if (!validatePackage(pkg).valid || pkg.meta.completionLevel === "incomplete") throw new Error("reader.task.candidate_invalid");
      const data = { package: structuredClone(pkg), session: createSession(pkg), page: "overview" as const };
      if (new TextEncoder().encode(serializeReadingFile(data)).byteLength > MAX_PACKAGE_BYTES) throw new Error("reader.task.candidate_too_large");
      return this.packageState({ ...state, taskOwner: validateReaderTaskOwner(updateOwner(state.taskOwner), this.runtime.instanceId) }, data);
    }, grantedPort);

  commitReadingTaskTerminal = async (requestRef: string, binding: TaskTerminalBinding, delivery: TerminalDelivery,
    grantedPort?: UserDataDocumentOperationPort): Promise<ReaderTerminalCommit<ReaderConsumptionDecision>> => this.enqueueOwner(() => this.commitReadingTerminalNow(requestRef, binding, delivery, grantedPort === undefined ? undefined : { grantedPort }));

  private async commitReadingTerminalNow(requestRef: string, binding: TaskTerminalBinding, delivery: TerminalDelivery,
    options?: ReaderOwnerCommitOptions): Promise<ReaderTerminalCommit<ReaderConsumptionDecision>> {
    let decision: ReaderConsumptionDecision | null = null;
    const commit = await this.commitOwnerMutationNow(state => {
      const next = consumeReaderReadingTerminal(state.taskOwner, requestRef, binding, delivery, state.loaded ? state.package : null);
      decision = next;
      if (!next.activated || !delivery.candidate) return { ...state, taskOwner: next.owner };
      const data = { package: structuredClone(delivery.candidate), session: createSession(delivery.candidate), page: "overview" as const, deliveredImages: options?.deliveredImages ?? {} };
      if (new TextEncoder().encode(serializeReadingFile(data)).byteLength > MAX_PACKAGE_BYTES) {
        data.deliveredImages = omitOptionalDeliveredReadingImages(data.deliveredImages, data.package);
        if (new TextEncoder().encode(serializeReadingFile(data)).byteLength > MAX_PACKAGE_BYTES) throw new Error("reader.task.candidate_too_large");
      }
      return this.packageState({ ...state, taskOwner: next.owner }, data);
    }, options?.grantedPort, options?.afterReadback);
    if (!decision) throw new Error("reader.task.owner_decision_missing");
    return { commit, decision };
  }

  commitQuestionTaskTerminal = async (requestRef: string, binding: TaskTerminalBinding, target: QuestionTaskTarget,
    grantedPort?: UserDataDocumentOperationPort): Promise<ReaderTerminalCommit<ReaderQuestionConsumptionDecision>> => this.enqueueOwner(() => this.commitQuestionTerminalNow(requestRef, binding, target, grantedPort === undefined ? undefined : { grantedPort }));

  private async commitQuestionTerminalNow(requestRef: string, binding: TaskTerminalBinding, target: QuestionTaskTarget,
    options?: ReaderOwnerCommitOptions): Promise<ReaderTerminalCommit<ReaderQuestionConsumptionDecision>> {
    let decision: ReaderQuestionConsumptionDecision | null = null;
    const entry = this.state.taskOwner.entries.find(value => value.requestRef === requestRef);
    let correctionReference: ReaderCorrectionReference | null = null;
    if (entry && target.answer?.correctionCandidate && target.seal && binding.status === "completed" && this.host.documents) {
      try { correctionReference = await createReaderCorrectionReference(entry, target, this.host.documents); }
      catch (cause) { if (!(cause instanceof Error) || !cause.message.startsWith("reader.correction.")) throw cause; }
    }
    const commit = await this.commitOwnerMutationNow(state => {
      const next = consumeReaderQuestionTerminal(state.taskOwner, requestRef, binding, target, state.loaded ? state.package : null, state.questions, correctionReference);
      decision = next;
      return { ...state, taskOwner: next.owner, questions: next.questions,
        ...(next.activated ? { selectedQuestionId: target.question.requestRef, answerPresentation: null } : {}) };
    }, options?.grantedPort, options?.afterReadback);
    if (!decision) throw new Error("reader.task.owner_decision_missing");
    return { commit, decision };
  }
  selectQuestion = (id: string): void => {
    if (this.acceptsInteraction() && this.state.questions.some(entry => entry.id === id)) this.replace({ ...this.state, selectedQuestionId: id, answerPresentation: null });
  };
  openAnswerPresentation = (id: string, kind: AnswerPresentation["kind"]): void => {
    const entry = this.state.questions.find(value => value.id === id);
    if (!this.acceptsInteraction() || !entry || !compatibleQuestion(entry, this.state.package) || !canDisplayQuestion(entry, this.state.package, this.state.session)) return;
    this.replace({ ...this.state, selectedQuestionId: id, answerPresentation: kind === "explanation" ? null : startAnswerPresentation(this.state.package, entry, kind) });
  };
  actOnAnswer = (action: ReaderViewAction): void => {
    const presentation = this.state.answerPresentation;
    const entry = this.state.questions.find(value => value.id === presentation?.questionId);
    if (!this.acceptsInteraction() || !presentation || !entry || !compatibleQuestion(entry, this.state.package) || !canDisplayQuestion(entry, this.state.package, this.state.session) || action.type === "reveal") return;
    const next = reduceReadingSession(createAnswerPackage(this.state.package, entry), presentation.session, action);
    if (next.changed) this.replace({ ...this.state, answerPresentation: { ...presentation, session: next.session } });
  };
  private async readQuestionCorrection(id: string) {
    const question = this.state.questions.find(entry => entry.id === id);
    const owner = this.state.taskOwner.entries.find(entry => entry.requestRef === id);
    if (!question?.answer || !question.correctionReference || !owner || !this.host.documents) throw new Error("reader.correction.reference_required");
    const candidate = await loadReaderCorrectionCandidate(question.correctionReference, question.context, question.answer, owner, this.taskDocumentRegistry(), this.host.documents);
    return { question, owner, candidate };
  }

  loadQuestionCorrection = (id: string): Promise<void> => this.runFileOperation(async () => {
    const { question, candidate } = await this.readQuestionCorrection(id);
    this.replace({ ...this.state, questions: this.state.questions.map(entry => entry.id === id ? { ...question, answer: { ...question.answer!, correctionCandidate: candidate } } : entry), error: null }, false);
  });

  exportQuestionCorrection = (id: string): Promise<void> => this.runFileOperation(async () => {
    const { candidate } = await this.readQuestionCorrection(id);
    const saved = await this.host.savePackage(serializeReadingFile({ package: candidate.package, session: createSession(candidate.package), page: "overview",
      deliveredImages: projectDeliveredReadingImages(this.state.deliveredImages, candidate.package) }));
    if (saved) this.replace({ ...this.state, error: null, lastExportPath: saved.relativePath }, false);
  });

  exportHistoryCorrection = (reference: ReaderTaskHistoryReference, requestRef: string): Promise<void> => this.runFileOperation(async () => {
    const page = await this.loadTaskHistoryPage(reference), item = page?.records.find(value => value.entry.requestRef === requestRef);
    const question = item?.question;
    if (!item || !question?.answer || !question.correctionReference || !this.host.documents) throw new Error("reader.correction.history_entry_required");
    const candidate = await loadReaderCorrectionCandidate(question.correctionReference, question.context, question.answer, item.entry, this.taskDocumentRegistry(), this.host.documents);
    const saved = await this.host.savePackage(serializeReadingFile({ package: candidate.package, session: createSession(candidate.package), page: "overview",
      deliveredImages: projectDeliveredReadingImages(this.state.deliveredImages, candidate.package) }));
    if (saved) this.replace({ ...this.state, error: null, lastExportPath: saved.relativePath }, false);
  });

  adoptQuestionCorrection = (id: string, confirmation: ReaderCorrectionConfirmation): Promise<void> => this.runFileOperation(() => this.enqueueOwner(async () => {
    const question = this.state.questions.find(entry => entry.id === id), reference = question?.correctionReference;
    if (!question || !reference || !record(confirmation) || Object.keys(confirmation).sort().join(",") !== "baselinePackageId,baselineRevision,candidateRevision,packageSha256,requestRef"
      || confirmation.requestRef !== id || confirmation.baselinePackageId !== question.context.packageId || confirmation.baselineRevision !== question.context.packageRevision
      || confirmation.candidateRevision !== reference.packageRevision || confirmation.packageSha256 !== reference.packageSha256) throw new Error("reader.correction.confirmation_mismatch");
    const currentIsCandidate = this.state.loaded && this.state.package.meta.id === reference.packageId && this.state.package.meta.revision === reference.packageRevision
      && this.host.documents && await this.host.documents.digest(new TextEncoder().encode(canonicalReadingJson(this.state.package))) === reference.packageSha256;
    if (currentIsCandidate) { await this.commitOwnerMutationNow(state => state); return; }
    const currentIsBaseline = () => this.state.loaded && this.state.package.meta.id === question.context.packageId && this.state.package.meta.revision === question.context.packageRevision;
    if (!currentIsBaseline()) throw new Error("reader.correction.baseline_changed");
    const { candidate } = await this.readQuestionCorrection(id);
    if (!currentIsBaseline()) throw new Error("reader.correction.baseline_changed");
    const data = { package: candidate.package, session: createSession(candidate.package), page: "overview" as const,
      deliveredImages: projectDeliveredReadingImages(this.state.deliveredImages, candidate.package) };
    if (new TextEncoder().encode(serializeReadingFile(data)).byteLength > MAX_PACKAGE_BYTES) throw new Error("reader.correction.package_too_large");
    const next = this.packageState(this.state, data);
    this.pendingPublication = { kind: "correction", plan: null, candidate: next, bytes: serializeReaderState(next), expectedRevision: this.storeRevision, changeVersion: this.changeVersion + 1 };
    await this.finishPublicationNow();
  }));
  selectEvidence = (selectedEvidence: string | null): void => {
    if (this.acceptsInteraction() && (selectedEvidence === null || this.state.package.evidence.some((entry) => entry.id === selectedEvidence))) this.replace({ ...this.state, selectedEvidence });
  };
  prepareSource = (): Promise<void> => this.runFileOperation(async () => {
    const control = new AbortController();
    this.sourceAbort = control;
    try {
      const prepared = await this.host.prepareSource({ signal: control.signal, progress: (sourceProgress) => {
        if (!this.disposed) this.replace({ ...this.state, sourceProgress }, false);
      } });
      if (prepared && !control.signal.aborted) {
        const state = { ...this.state, preparedSource: prepared.source, preparedSourceBinding: prepared.binding, sourceProgress: null, error: null };
        this.replace({ ...state, taskDraft: bindTaskSources(state.taskDraft, readerTaskSources(state)) });
        await this.flushPersistent();
      }
    } catch (cause) {
      if (control.signal.aborted) throw new Error("reader.source.cancelled");
      throw cause;
    } finally {
      this.sourceAbort = null;
      if (!this.disposed) this.replace({ ...this.state, sourceProgress: null }, false);
    }
  });
  cancelSource = (): void => { this.sourceAbort?.abort(); };
  clearPreparedSource = (): void => {
    if (!this.acceptsInteraction()) return;
    const state = { ...this.state, preparedSource: null, preparedSourceBinding: null };
    this.replace({ ...state, taskDraft: bindTaskSources(state.taskDraft, readerTaskSources(state)) });
  };

  private replacePackage(data: Pick<ReaderSnapshot, "package" | "session" | "page"> & Partial<Pick<ReaderSnapshot, "deliveredImages">>): void {
    this.replace(this.packageState(this.state, { ...data, deliveredImages: data.deliveredImages ?? {} }));
  }

  private packageState(previous: ReaderSnapshot, data: Pick<ReaderSnapshot, "package" | "session" | "page"> & Partial<Pick<ReaderSnapshot, "deliveredImages">>): ReaderSnapshot {
    if (previous.package.meta.id !== data.package.meta.id || previous.package.meta.revision !== data.package.meta.revision) this.chat.discard();
    const state = { ...previous, ...data, deliveredImages: data.deliveredImages ?? {}, loaded: true, error: null, selectedEvidence: null, selectedQuestionId: null, answerPresentation: null };
    return { ...state, taskDraft: bindTaskSources(state.taskDraft, readerTaskSources(state)), questionOptions: reconcileQuestionOptions(state.questionOptions, state.package, state.session, state.questions) };
  }

  retrySave = async (): Promise<void> => {
    if (this.pendingPublication) await this.enqueueOwner(() => this.finishPublicationNow());
    await this.flushPersistent();
  };

  private runFileOperation(work: () => Promise<void>): Promise<void> {
    if (!this.acceptsInteraction()) return Promise.resolve();
    this.replace({ ...this.state, busy: true, error: null }, false);
    const operation = work().catch((cause: unknown) => {
      const code = cause instanceof Error ? cause.message : "";
      const error = this.pendingPublication && this.state.storageState === "failed" ? this.state.error : code === "reader.correction.baseline_changed" ? "当前阅读包已变化，未采纳旧纠错候选。" :
        code === "reader.correction.confirmation_mismatch" ? "纠错确认信息已变化，请重新核对候选。" :
        code.startsWith("reader.correction.") ? "纠错候选或冻结基线未能核实，原阅读包未改变。" :
        code === "reader.source.scanned_pdf_unsupported" ? "该 PDF 没有可提取的文本，当前不支持扫描 PDF，未执行 OCR。" :
        code === "reader.source.cancelled" || this.sourceAbort?.signal.aborted ? "已取消预读，原有材料与阅读内容未改变。" :
          code.startsWith("reader.source.") ? "原文预读未完成：格式不受支持、没有可提取文本或超出安全上限。原有内容未改变。" :
            "文件操作或实例暂存未完成，当前内容仍保留。可重试现场暂存或导出阅读包。";
      if (!this.disposed) this.replace({ ...this.state, error }, false);
    }).finally(() => {
      this.operation = null;
      if (!this.disposed) this.replace({ ...this.state, busy: false }, false);
    });
    this.operation = operation;
    return operation;
  }

  private acceptsInteraction(): boolean { return !this.disposed && !this.suspended && !this.state.busy && this.pendingPublication === null; }

  private mayReplacePackage(): boolean {
    if (!this.state.dirty || this.state.package.meta.synthetic) return true;
    this.replace({ ...this.state, error: "当前阅读进度尚未暂存。请先重试现场暂存或导出阅读包，再切换阅读包。" }, false);
    return false;
  }

  private replace(state: ReaderSnapshot, persist = true): void {
    this.state = persist ? { ...state, dirty: true, storageState: "pending" } : state;
    if (persist) {
      this.changeVersion += 1;
      if (this.persistenceTimer !== null) this.host.cancel(this.persistenceTimer);
      this.persistenceTimer = this.host.schedule(() => { this.persistenceTimer = null; void this.flushPersistent().catch(() => this.diagnostic("persistence_failed")); }, 400);
    }
    this.emit();
    this.schedulePlay();
    if (this.statusTimer !== null) this.host.cancel(this.statusTimer);
    if (this.disposed || this.suspended) return;
    this.statusTimer = this.host.schedule(() => {
      this.statusTimer = null;
      void this.flushStatus().catch(() => this.diagnostic("status_publish_failed"));
    }, 300);
  }

  private emit(): void { for (const listener of this.listeners) listener(); }

  /** The original controller and store tails remain the only owner writers. */
  private commitOwnerMutation(transform: (state: ReaderSnapshot) => ReaderSnapshot,
    grantedPort?: UserDataDocumentOperationPort): Promise<ReaderOwnerCommit> {
    return this.enqueueOwner(() => this.commitOwnerMutationNow(transform, grantedPort));
  }

  private enqueueOwner<T>(work: () => Promise<T>): Promise<T> {
    if (this.persistenceTimer !== null) this.host.cancel(this.persistenceTimer);
    this.persistenceTimer = null;
    const operation = this.persistenceTail.then(work);
    this.persistenceTail = operation.then(() => undefined, () => undefined);
    return operation;
  }

  private async commitOwnerMutationNow(transform: (state: ReaderSnapshot) => ReaderSnapshot, grantedPort?: UserDataDocumentOperationPort,
    afterReadback?: (commit: ReaderOwnerCommit, operation: UserDataDocumentStore) => Promise<void>): Promise<ReaderOwnerCommit> {
    const documents = this.host.documents;
    if (!documents) return Promise.reject(new Error("reader.task.document_host_unavailable"));
    if (this.pendingPublication) throw new Error("reader.publication.retry_required");
    if (this.persistenceTimer !== null) this.host.cancel(this.persistenceTimer);
    this.persistenceTimer = null;
      if (this.disposed) throw new Error("reader.task.owner_disposed");
      const previousBytes = serializeReaderState(this.state);
      const next = transform(this.state);
      const bytes = serializeReaderState(next);
      const changed = previousBytes.byteLength !== bytes.byteLength || previousBytes.some((value, index) => value !== bytes.at(index));
      if (changed) {
        this.changeVersion += 1;
        this.replace({ ...next, dirty: true, storageState: "pending" }, false);
      }
      const version = this.changeVersion;
      const needsSave = version > this.persistedVersion;
      const work = async (store: UserDataDocumentStore): Promise<ReaderOwnerCommit> => {
        const saved = needsSave ? await store.save(this.storeRevision, bytes) : await store.load();
        if (saved.bytes === null || saved.recovered) throw new Error("reader.task.owner_save_unconfirmed");
        const actual = await store.load();
        if (actual.revision !== saved.revision || actual.bytes === null || actual.recovered
          || actual.bytes.byteLength !== bytes.byteLength || actual.bytes.some((value, index) => value !== bytes.at(index))) throw new Error("reader.task.owner_readback_mismatch");
        const commit = { stateRevision: actual.revision, changeVersion: version, bodySha256: await documents.digest(actual.bytes), bytes: actual.bytes.slice() };
        await afterReadback?.(commit, store);
        return commit;
      };
      try {
        const receipt = grantedPort === undefined ? await work(this.host.store) : await documents.withGrantedPort("reading-session-v1", grantedPort, work);
        this.storeRevision = receipt.stateRevision;
        this.persistedVersion = Math.max(this.persistedVersion, version);
        if (this.changeVersion === version) this.state = { ...this.state, dirty: false, storageState: "saved",
          error: this.state.error === "结果尚未确认保存，原任务与接收责任仍保留。" ? null : this.state.error };
        this.emit();
        if (!this.suspended) await this.flushStatus().catch(() => this.diagnostic("status_publish_failed"));
        return receipt;
      } catch (cause) {
        this.state = { ...this.state, dirty: true, storageState: "failed", error: "结果尚未确认保存，原任务与接收责任仍保留。" };
        this.emit();
        throw cause;
      }
  }

  private flushPersistent(): Promise<void> {
    if (this.persistenceTimer !== null) this.host.cancel(this.persistenceTimer);
    this.persistenceTimer = null;
    if (this.pendingPublication) return this.enqueueOwner(async () => { await this.finishPublicationNow(); });
    const version = this.changeVersion;
    if (version <= this.persistedVersion) return this.persistenceTail;
    const bytes = serializeReaderState(this.state);
    const next = this.persistenceTail.then(async () => {
      if (version <= this.persistedVersion) return;
      try {
        const result = await this.host.store.save(this.storeRevision, bytes);
        this.storeRevision = result.revision;
        this.persistedVersion = version;
        if (this.changeVersion === version) this.state = { ...this.state, dirty: false, storageState: "saved" };
        this.emit();
        await this.flushStatus().catch(() => this.diagnostic("status_publish_failed"));
      } catch (cause) {
        this.state = { ...this.state, dirty: true, storageState: "failed", error: "实例暂存未确认，当前阅读进度和草稿仍保留。可重试现场暂存或导出阅读包。" };
        this.emit();
        throw cause;
      }
    });
    this.persistenceTail = next.catch(() => undefined);
    return next;
  }

  private schedulePlay(): void {
    if (this.playTimer !== null) this.host.cancel(this.playTimer);
    this.playTimer = null;
    if (!this.acceptsInteraction() || this.state.page !== "visual_novel" || !this.state.session.settings.autoPlay) return;
    const player = getPlayerView(this.state.package, this.state.session);
    if (!player.scene || player.ended || player.choices.length > 0 || (player.atSceneEnd && player.scene.checkpointId)) return;
    const speed = this.state.session.settings.textSpeed;
    const delay = speed === "instant" ? 1400 : speed === "fast" ? 2600 : speed === "slow" ? 7000 : 4400;
    this.playTimer = this.host.schedule(() => { this.playTimer = null; this.act({ type: "advance" }); }, delay);
  }

  private flushStatus(): Promise<void> {
    if (this.statusTimer !== null) this.host.cancel(this.statusTimer);
    this.statusTimer = null;
    const draft = readerStatus(this.state);
    const next = this.statusTail.then(async () => {
      if (this.disposed) return;
      let result;
      try {
        result = await this.runtime.publishStatus(this.runtimeRevision, draft);
      } catch (error) {
        const code = record(error) && typeof error.code === "string" ? error.code : error instanceof Error ? error.message : null;
        if (code !== "component.instance_status_revision_conflict") throw error;
        const current = await this.runtime.getStatus();
        if (current.instance.owner_id !== READER_COMPONENT_ID || current.instance.instance_id !== this.runtime.instanceId) throw new Error("reader.runtime.scope_mismatch");
        this.runtimeRevision = current.instance.revision;
        result = await this.runtime.publishStatus(this.runtimeRevision, draft);
      }
      this.runtimeRevision = result.instance.revision;
    });
    this.statusTail = next.catch(() => undefined);
    return next;
  }

  private async flushContent(): Promise<void> {
    // Only a handoff cache. This API is NOT the persistent reading-package store.
    const result = await this.runtime.publishContent(this.contentRevision, {
      title: this.state.package.meta.title.slice(0, 256), format_id: SESSION_FORMAT,
      text: serializeReadingFile(this.state), rich_document: null,
    });
    this.contentRevision = result.snapshot?.revision ?? this.contentRevision;
  }

  private diagnostic(cause: string): void {
    void this.runtime.reportDiagnostic(`${READER_COMPONENT_ID}.${cause}`).catch(() => undefined);
  }

  private stopTimers(): void {
    if (this.playTimer !== null) this.host.cancel(this.playTimer);
    if (this.statusTimer !== null) this.host.cancel(this.statusTimer);
    this.playTimer = null;
    this.statusTimer = null;
    if (this.persistenceTimer !== null) this.host.cancel(this.persistenceTimer);
    this.persistenceTimer = null;
  }

  async dispose(): Promise<void> {
    if (this.disposed) return;
    this.pauseProjection();
    this.chat.discard();
    await this.taskPreparationTail;
    await this.privateTasks?.dispose();
    await this.flushPersistent();
    this.disposed = true;
    this.readinessUnsubscribe?.();
    this.readinessUnsubscribe = null;
    this.stopTimers();
    this.handoffUnsubscribe?.();
    this.handoffUnsubscribe = null;
    this.listeners.clear();
  }
}
