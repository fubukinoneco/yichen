import type {
  WorkbenchPromptRequest,
  WorkbenchTaskPort,
  WorkbenchTaskRef,
  WorkbenchTaskRequest,
  WorkbenchTaskSnapshot,
  WorkbenchTerminalReport,
} from "./host-ports.js";
import {
  type ComponentSnapshot,
  cloneDeliveryTiming,
  cloneRichDocument,
  cloneRoundAttempt,
  cloneSession,
  cloneTemplate,
  type DeliveryTimingSummary,
  type DeliveryValidationOutcome,
  type GeneratedRow,
  type GenerationSession,
  type IdFactory,
  isPositiveFiniteInteger,
  localIdFactory,
  type RichDocument,
  type RoundAttempt,
  type RoundState,
  recordValue,
  recordWithValue,
  SESSION_CACHE_LIMIT_BYTES,
  sortRowEntries,
  type TemplateDefinition,
} from "./model.js";
import { buildBatchPrompt, buildSingleRowPrompt } from "./prompt-builder.js";
import {
  type BatchValidationResult,
  validateBatchResponse,
  validateSingleRowResponse,
} from "./result-validator.js";
import {
  templateForUse,
  validateRichDocumentForSubmission,
  validateTemplate,
  validateTemplateForSubmission,
} from "./template-model.js";

export { SESSION_CACHE_LIMIT_BYTES } from "./model.js";

const SESSION_CACHE_METADATA_HEADROOM_BYTES = 4_096;
const TRANSPORT_ATTEMPTS = 3;
const TRANSPORT_RETRY_DELAY_MS = 500;
const SESSION_CAPACITY_ERROR =
  "生成结果超过会话可保存的容量。已接收结果仍保留；可减少轮数或模板规模后重试。";
const TABLE_STRUCTURE_ERROR = "工作台交付的灵感表未通过结构校验。";
const ROW_STRUCTURE_ERROR = "工作台交付的单行灵感未通过结构校验。";

function isCapacityFailure(validation: BatchValidationResult): boolean {
  return !validation.ok && validation.issues.every((item) => item.code === "result_too_large");
}

export interface ControllerOptions {
  template: TemplateDefinition;
  workbench: WorkbenchTaskPort;
  createRequestId: () => string;
  idFactory?: IdFactory;
  now?: () => string;
  pollDelayMs?: number;
  wait?: (delayMs: number) => Promise<void>;
  onChange?: (snapshot: ComponentSnapshot) => void;
  onDeliveryWarning?: (message: string) => void;
  durable?: Readonly<{
    beforeSubmit: (request: WorkbenchTaskRequest, snapshot: ComponentSnapshot, expectedDraftRevision?: number) => Promise<void>;
    beforeAck: (report: WorkbenchTerminalReport, disposition: "accepted" | "dropped", reason: string | undefined, snapshot: ComponentSnapshot) => Promise<void>;
    cancelOriginal?: () => Promise<void>;
  }>;
}

type Listener = (snapshot: ComponentSnapshot) => void;

type OperationContext = {
  readonly epoch: number;
  readonly firstRoundDraftRevision: number | undefined;
  cancelOnSupersede: boolean;
};

type SingleRowProcessResult =
  | { state: "succeeded"; row: GeneratedRow; execution_ref: string; report?: WorkbenchTerminalReport }
  | { state: "failed"; message: string }
  | { state: "unconfirmed" }
  | { state: "stopped" }
  | { state: "superseded" };

type PollingOutcome =
  | {
      state: "terminal";
      result: WorkbenchTaskSnapshot;
      report: WorkbenchTerminalReport;
    }
  | { state: "superseded" }
  | { state: "unresolved"; code: string };

function originalTaskAuthorityLost(code: string | null): boolean {
  return code === "llm.workbench.task_interrupted_by_restart" || code === "inspiration.task_origin_unverified";
}

export class InspirationGeneratorController {
  private template: TemplateDefinition;
  private extraPrompt: RichDocument = { parts: [{ kind: "text", text: "" }] };
  private readonly workbench: WorkbenchTaskPort;
  private readonly createRequestId: () => string;
  private readonly idFactory: IdFactory;
  private readonly now: () => string;
  private readonly pollDelayMs: number;
  private readonly wait: (delayMs: number) => Promise<void>;
  private readonly onDeliveryWarning: (message: string) => void;
  private readonly durable: ControllerOptions["durable"];
  private readonly listeners = new Set<Listener>();
  private session: GenerationSession | null = null;
  private activeTask: WorkbenchTaskRef | null = null;
  private activeTaskEpoch: number | null = null;
  private deliveryTiming: DeliveryTimingSummary | null = null;
  private readonly reattachRequiredAssetIds = new Set<string>();
  private running: Promise<void> | null = null;
  private operationEpoch = 0;
  private currentOperation: OperationContext | null = null;
  private detached = false;
  private accountedSession: GenerationSession | null = null;
  private accountedSessionBaseBytes = 0;
  private accountedRoundBytes = 0;
  private readonly accountedRoundSizes = new Map<string, number>();

  constructor(options: ControllerOptions) {
    this.template = cloneTemplate(options.template);
    this.workbench = options.workbench;
    this.createRequestId = options.createRequestId;
    this.idFactory = options.idFactory ?? localIdFactory;
    this.now = options.now ?? (() => new Date().toISOString());
    this.pollDelayMs = options.pollDelayMs ?? 1_500;
    this.wait = options.wait ?? (async () => undefined);
    this.onDeliveryWarning = options.onDeliveryWarning ?? (() => undefined);
    this.durable = options.durable;
    if (options.onChange) this.listeners.add(options.onChange);
  }

  subscribe(listener: Listener): () => void {
    this.listeners.add(listener);
    listener(this.getListenerSnapshot());
    return () => this.listeners.delete(listener);
  }

  getSnapshot(): ComponentSnapshot {
    return this.beforeCommitProjection ?? this.captureSnapshot();
  }

  private beforeCommitProjection: ComponentSnapshot | null = null;

  private captureSnapshot(): ComponentSnapshot {
    return {
      template: cloneTemplate(this.template),
      extra_prompt: cloneRichDocument(this.extraPrompt),
      rounds_input: this.session?.target_rounds ?? 5,
      session: this.session ? cloneSession(this.session) : null,
      active_execution_ref: this.activeTask?.execution_ref ?? null,
      delivery_timing: cloneDeliveryTiming(this.deliveryTiming),
      reattach_required_asset_ids: [...this.reattachRequiredAssetIds].sort(),
    };
  }

  restore(snapshot: ComponentSnapshot): void {
    if (this.detached || this.running || this.activeTask) throw new Error("inspiration_restore_busy");
    this.template = cloneTemplate(snapshot.template);
    this.extraPrompt = cloneRichDocument(snapshot.extra_prompt);
    this.session = snapshot.session ? cloneSession(snapshot.session) : null;
    this.deliveryTiming = cloneDeliveryTiming(snapshot.delivery_timing);
    this.reattachRequiredAssetIds.clear();
    for (const id of [...snapshot.reattach_required_asset_ids, ...this.referencedAssetIds()]) {
      this.reattachRequiredAssetIds.add(id);
    }
    this.resetSessionAccounting(this.session);
    this.emit();
  }

  /** Adopts a report for the captured execution only; recovery cannot submit. */
  private adoptRecoveredReport(callerKey: string, report: WorkbenchTerminalReport): { disposition: "accepted" | "dropped"; reason?: string } {
    const session = this.requireSession();
    const round = session.rounds.find((item) => item.attempts.some((attempt) => attempt.external_task_ref === callerKey));
    const attempt = round?.attempts.find((item) => item.external_task_ref === callerKey);
    if (!round || !attempt || attempt.execution_ref !== undefined && attempt.execution_ref !== report.execution_ref) {
      throw new Error("inspiration_recovery_attempt_mismatch");
    }
    this.beforeCommitProjection = this.captureSnapshot();
    attempt.execution_ref = report.execution_ref;
    let reason: string | undefined;
    let capacityRejected = false;
    if (report.terminal_disposition !== "completed" || session.stop_requested) {
      round.status = session.stop_requested ? "stopped" : "failed";
      attempt.status = report.terminal_disposition === "cancelled" || session.stop_requested ? "cancelled" : "failed";
      round.last_error = session.stop_requested ? "用户已停止生成。" : this.terminalFailureMessage(report);
      if (report.terminal_disposition === "completed") reason = round.last_error;
    } else if (attempt.business_object_id === `round:${round.round_id}`) {
      const checked = validateBatchResponse({ raw: report.result_summary, template: session.template,
        generationSessionId: session.generation_session_id, roundId: round.round_id,
        roundIndex: round.round_index, candidateRevisions: round.candidate_revisions });
      if (checked.ok && this.canReplaceRoundRows(session, round, checked.rows)) {
        round.rows = checked.rows;
        attempt.status = "succeeded";
        round.status = "accepted";
      } else {
        capacityRejected = checked.ok || isCapacityFailure(checked);
        reason = capacityRejected ? SESSION_CAPACITY_ERROR : TABLE_STRUCTURE_ERROR;
      }
    } else {
      const original = round.rows.find((item) =>
        attempt.business_object_id === `row:${round.round_id}:${item.row_entry_id}:${item.candidate_revision}`);
      const checked = original ? validateSingleRowResponse({ raw: report.result_summary, template: session.template,
        generationSessionId: session.generation_session_id, roundId: round.round_id, roundIndex: round.round_index,
        rowEntryId: original.row_entry_id, candidateRevision: original.candidate_revision }) : null;
      const row = checked?.ok ? checked.rows[0] : undefined;
      const replacement = row && { ...row, ...(original?.rejected_history ? { rejected_history: original.rejected_history } : {}) };
      if (original && replacement && this.canReplaceSingleRow(session, round, original, replacement)) {
        const index = round.rows.indexOf(original);
        round.rows.splice(index, 1, replacement);
        attempt.status = "succeeded";
        round.status = "accepted";
      } else {
        capacityRejected = Boolean(row) || (checked !== null && isCapacityFailure(checked));
        reason = capacityRejected ? SESSION_CAPACITY_ERROR : ROW_STRUCTURE_ERROR;
      }
    }
    if (reason !== undefined && !session.stop_requested) {
      attempt.status = capacityRejected ? "failed" : "invalid";
      round.status = capacityRejected ? "failed" : "validation_failed";
      round.last_error = reason;
    }
    session.phase = session.stop_requested ? "stopped" : session.rounds.length === session.target_rounds &&
      session.rounds.every((item) => item.status === "accepted") ? "completed" : "results";
    this.touch();
    this.refreshAllRoundAccounting(session);
    return reason === undefined ? { disposition: "accepted" } : { disposition: "dropped", reason };
  }

  async commitRecoveredReport(callerKey: string, report: WorkbenchTerminalReport): Promise<void> {
    if (!this.durable) throw new Error("inspiration_execution_not_owned");
    const previous = this.getSnapshot();
    try {
      const recovered = this.adoptRecoveredReport(callerKey, report);
      await this.durable.beforeAck(report, recovered.disposition, recovered.reason, this.captureSnapshot());
    } catch (error) {
      this.beforeCommitProjection = null;
      this.restore(previous);
      throw error;
    }
    this.publishCommittedResult(report.execution_ref);
  }

  endRecoveredAttempt(callerKey: string): void {
    const session = this.requireSession();
    const round = session.rounds.find((item) => item.attempts.some((attempt) => attempt.external_task_ref === callerKey));
    const attempt = round?.attempts.find((item) => item.external_task_ref === callerKey);
    if (!round || !attempt) throw new Error("inspiration_recovery_attempt_mismatch");
    attempt.status = "failed";
    round.status = "failed";
    session.phase = "results";
    this.touch();
    this.emit();
  }

  markInterruptedAttempt(callerKey: string, workerReplaced: boolean): void {
    const session = this.session;
    const round = session?.rounds.find((item) => item.attempts.some((attempt) => attempt.external_task_ref === callerKey));
    const attempt = round?.attempts.find((item) => item.external_task_ref === callerKey);
    if (!session || !round || !attempt || (attempt.status !== "submitted" && attempt.status !== "pending")) return;
    attempt.status = "interrupted";
    if (round.status === "running") round.status = "failed";
    round.last_error = workerReplaced ? "工作台进程已更换，原任务结果未确认。" : "无法确认原任务所属的工作台进程。";
    if (session.phase === "generating" || session.phase === "stopping") session.phase = "results";
    this.touch();
    this.emit();
  }

  markUnconfirmedAcknowledgement(): void {
    const session = this.session;
    if (!session) return;
    const awaiting = session.phase === "generating" || session.phase === "stopping";
    if (!awaiting && session.last_error !== undefined) return;
    if (awaiting) session.phase = "results";
    session.last_error ??= "结果已保存，原工作台签收未确认。";
    this.touch();
    this.emit();
  }

  reset(): void {
    if (this.detached) return;
    const task = this.activeTask;
    if (this.currentOperation) this.currentOperation.cancelOnSupersede = true;
    this.operationEpoch += 1;
    this.currentOperation = null;
    this.running = null;
    this.activeTask = null;
    this.activeTaskEpoch = null;
    this.deliveryTiming = null;
    this.session = null;
    this.resetSessionAccounting(null);
    this.emit();
    if (task) void this.cancelTaskBestEffort(task);
  }

  detach(): void {
    if (this.detached) return;
    this.detached = true;
    this.operationEpoch += 1;
    this.currentOperation = null;
    this.running = null;
    this.listeners.clear();
  }

  setTemplate(template: TemplateDefinition): void {
    if (this.isBusy())
      throw new Error("生成进行中不能修改模板。请先停止并等待当前任务结束。");
    const errors = validateTemplate(template);
    if (errors.length) throw new Error(errors.join(" "));
    this.template = templateForUse(template);
    this.pruneReattachRequiredAssets();
    this.emit();
  }

  setExtraPrompt(richDocument: RichDocument): void {
    if (this.isBusy()) throw new Error("生成进行中不能修改额外提示词。");
    this.extraPrompt = cloneRichDocument(richDocument);
    this.pruneReattachRequiredAssets();
    this.emit();
  }

  isBusy(): boolean {
    return (
      this.session?.phase === "generating" ||
      this.session?.phase === "stopping" ||
      Boolean(this.running || this.activeTask)
    );
  }

  async generate(roundCount: number, expectedDraftRevision?: number): Promise<void> {
    if (this.detached) throw new Error("inspiration_controller_detached");
    if (!isPositiveFiniteInteger(roundCount))
      throw new Error("轮数必须是正整数，且不能是无限值。");
    if (this.isBusy()) throw new Error("已有生成任务正在运行。");
    const template = templateForUse(this.template);
    const errors = validateTemplateForSubmission(template);
    errors.push(
      ...validateRichDocumentForSubmission(this.extraPrompt, "额外提示词"),
    );
    const unavailableAssets = this.referencedAssetIds().filter((assetId) =>
      this.reattachRequiredAssetIds.has(assetId),
    );
    if (unavailableAssets.length > 0) {
      errors.push("图片资产需要重新附加后才能提交。");
    }
    if (errors.length) throw new Error(errors.join(" "));
    const sessionId = this.idFactory.next("generation_session");
    const startedAt = this.now();
    const session: GenerationSession = {
      schema_version: "1",
      generation_session_id: sessionId,
      template,
      extra_prompt: cloneRichDocument(this.extraPrompt),
      target_rounds: roundCount,
      phase: "generating",
      stop_requested: false,
      cache_limit_reached: false,
      // Materialize rounds lazily so a very large, finite user value does not
      // allocate an equally large array before the first Workbench request.
      rounds: [this.createRound(1)],
      created_at: startedAt,
      updated_at: startedAt,
    };
    this.session = session;
    this.resetSessionAccounting(session);
    const epoch = this.beginOperation(expectedDraftRevision);
    const operation = this.runInitialGeneration(session, epoch);
    this.running = operation;
    this.emit();
    try {
      await operation;
    } finally {
      if (
        this.isCurrentOperation(session, epoch) &&
        this.running === operation
      ) {
        this.refreshAllRoundAccounting(session);
        this.running = null;
        if (this.hasActiveTaskForEpoch(epoch)) {
          this.emit();
        } else if (session.phase === "generating")
          this.finishSessionIfIdle(session, epoch);
        else this.emit();
      }
    }
  }

  async stop(): Promise<void> {
    if (this.beforeCommitProjection) return;
    if (!this.durable || !this.session || !this.isBusy()) {
      this.reset();
      return;
    }
    this.session.stop_requested = true;
    this.touch();
    this.emit();
    if (this.activeTask !== null) await this.cancelTaskBestEffort(this.activeTask);
    else await this.durable.cancelOriginal?.();
  }

  async rejectAndRegenerateRound(
    roundId: string,
    reason = "用户否决本轮",
  ): Promise<void> {
    const session = this.requireSession();
    if (this.isBusy()) throw new Error("请等待当前任务结束后再重生整轮。");
    if (
      session.cache_limit_reached ||
      !this.hasSessionCapacity(session, 65_536)
    ) {
      throw new Error(SESSION_CAPACITY_ERROR);
    }
    const round = session.rounds.find((item) => item.round_id === roundId);
    if (!round) throw new Error("目标轮次不存在。");
    for (const row of round.rows) {
      row.status = "rejected";
      row.rejection_reason = reason;
    }
    round.rejected_rows.push(...round.rows);
    round.rows = [];
    round.status = "rejected";
    delete round.last_error;
    if (round.attempts.length)
      round.attempt_history.push(round.attempts.map(cloneRoundAttempt));
    round.attempts = [];
    session.stop_requested = false;
    session.phase = "generating";
    const epoch = this.beginOperation();
    const operation = this.runRoundRegeneration(session, round, epoch);
    this.running = operation;
    this.refreshRoundAccounting(session, round);
    this.touch();
    this.emit();
    try {
      await operation;
    } finally {
      if (
        this.isCurrentOperation(session, epoch) &&
        this.running === operation
      ) {
        this.refreshRoundAccounting(session, round);
        this.running = null;
        if (this.hasActiveTaskForEpoch(epoch)) {
          this.emit();
        } else if (session.phase === "generating")
          this.finishSessionIfIdle(session, epoch);
        else this.emit();
      }
    }
  }

  async rejectAndRegenerateRow(
    roundId: string,
    rowEntryId: string,
    reason = "用户否决此条",
  ): Promise<void> {
    const session = this.requireSession();
    if (this.isBusy()) throw new Error("请等待当前任务结束后再重生单条。");
    if (
      session.cache_limit_reached ||
      !this.hasSessionCapacity(session, 16_384)
    ) {
      throw new Error(SESSION_CAPACITY_ERROR);
    }
    const round = session.rounds.find((item) => item.round_id === roundId);
    const current = round?.rows.find((row) => row.row_entry_id === rowEntryId);
    const rowEntry = sortRowEntries(session.template.row_axis).find(
      (entry) => entry.row_entry_id === rowEntryId,
    );
    if (!round || !current || !rowEntry) throw new Error("目标行不存在。");
    const oldCandidate = {
      candidate_revision: current.candidate_revision,
      values: { ...current.values },
      combined_text: current.combined_text,
      reason,
    };
    const reservedRevision =
      (recordValue(round.candidate_revisions, rowEntryId) ??
        current.candidate_revision) + 1;
    const rejectedHistory =
      current.status === "valid"
        ? [...(current.rejected_history ?? []), oldCandidate]
        : [...(current.rejected_history ?? [])];
    current.candidate_revision = reservedRevision;
    current.values = {};
    current.combined_text = "";
    current.status = "pending";
    delete current.rejection_reason;
    current.rejected_history = rejectedHistory;
    round.status = "running";
    delete round.last_error;
    session.stop_requested = false;
    session.phase = "generating";
    round.candidate_revisions = recordWithValue(
      round.candidate_revisions,
      rowEntryId,
      reservedRevision,
    );
    this.refreshRoundAccounting(session, round);
    const epoch = this.beginOperation();
    const operation = this.runSingleRowRegeneration(
      session,
      round,
      rowEntry,
      current,
      reservedRevision,
      reason,
      epoch,
    );
    this.running = operation;
    this.touch();
    this.emit();
    try {
      await operation;
    } finally {
      if (
        this.isCurrentOperation(session, epoch) &&
        this.running === operation
      ) {
        this.refreshRoundAccounting(session, round);
        this.running = null;
        if (this.hasActiveTaskForEpoch(epoch)) {
          this.emit();
        } else if (session.phase === "generating")
          this.finishSessionIfIdle(session, epoch);
        else this.emit();
      }
    }
  }

  combine(): Array<{ round: RoundState; rows: GeneratedRow[] }> {
    if (this.isBusy()) throw new Error("生成尚未结束，暂时不能组合。");
    const session = this.requireSession();
    if (
      ![
        "completed",
        "completed_with_failures",
        "stopped",
        "results",
        "combine",
      ].includes(session.phase)
    ) {
      throw new Error("请先完成或停止生成。");
    }
    session.phase = "combine";
    this.touch();
    this.emit();
    return session.rounds.map((round) => ({
      round: { ...round, attempts: [...round.attempts], rows: [] },
      rows: round.rows.filter((row) => row.status === "valid"),
    }));
  }

  getValidRows(): GeneratedRow[] {
    return (
      this.session?.rounds.flatMap((round) =>
        round.rows
          .filter((row) => row.status === "valid")
          .map((row) => ({ ...row, values: { ...row.values } })),
      ) ?? []
    );
  }

  private async runInitialGeneration(
    session: GenerationSession,
    epoch: OperationContext,
  ): Promise<void> {
    try {
      if (session.stop_requested) return;
      await this.runRounds(session, epoch);
    } catch {
      await this.failOperation(
        session,
        epoch,
        session.rounds.filter(
          (round) => round.status === "planned" || round.status === "running",
        ),
        "工作台生成流程失败。",
      );
    }
  }

  private async runRoundRegeneration(
    session: GenerationSession,
    round: RoundState,
    epoch: OperationContext,
  ): Promise<void> {
    try {
      if (!this.isCurrentOperation(session, epoch) || session.stop_requested)
        return;
      await this.processRound(session, round, epoch);
      this.refreshRoundAccounting(session, round);
    } catch {
      await this.failOperation(
        session,
        epoch,
        [round],
        "工作台整轮重生流程失败。",
      );
    }
  }

  private async runSingleRowRegeneration(
    session: GenerationSession,
    round: RoundState,
    rowEntry: ReturnType<typeof sortRowEntries>[number],
    rejectedCandidate: GeneratedRow,
    candidateRevision: number,
    rejectionReason: string,
    epoch: OperationContext,
  ): Promise<void> {
    try {
      if (!this.isCurrentOperation(session, epoch) || session.stop_requested)
        return;
      const result = await this.processSingleRow(
        session,
        round,
        rowEntry,
        candidateRevision,
        rejectionReason,
        epoch,
      );
      if (!this.isCurrentOperation(session, epoch)) return;
      if (result.state === "superseded" || result.state === "unconfirmed") return;
      if (result.state === "stopped" || session.stop_requested) {
        rejectedCandidate.status = "failed";
        rejectedCandidate.rejection_reason = "单条重生已停止。";
        round.status = "stopped";
        return;
      }
      if (result.state === "failed") {
        rejectedCandidate.status = "failed";
        rejectedCandidate.rejection_reason = result.message;
        round.status = "failed";
        round.last_error = result.message;
        return;
      }
      const replacement: GeneratedRow = rejectedCandidate.rejected_history
        ? {
            ...result.row,
            rejected_history: [...rejectedCandidate.rejected_history],
          }
        : { ...result.row };
      if (
        !this.canReplaceSingleRow(
          session,
          round,
          rejectedCandidate,
          replacement,
        )
      ) {
        rejectedCandidate.status = "failed";
        rejectedCandidate.rejection_reason = SESSION_CAPACITY_ERROR;
        round.status = "failed";
        round.last_error = SESSION_CAPACITY_ERROR;
        session.cache_limit_reached = true;
        session.last_error = SESSION_CAPACITY_ERROR;
        if (result.report) await this.ackTerminalReport(result.report, "dropped", SESSION_CAPACITY_ERROR);
        return;
      }
      const index = round.rows.findIndex(
        (row) => row.row_entry_id === rowEntry.row_entry_id,
      );
      const previous = index < 0 ? undefined : round.rows.at(index);
      if (!previous) {
        round.status = "failed";
        round.last_error = "单条重生完成时目标行已不存在。";
        if (result.report) await this.ackTerminalReport(result.report, "dropped", round.last_error);
        return;
      }
      if (result.report) this.beforeCommitProjection = this.captureSnapshot();
      round.rows.splice(index, 1, replacement);
      round.status = "accepted";
      delete round.last_error;
      this.touch();
      if (result.report) {
        try {
          await this.ackTerminalReport(result.report, "accepted", undefined, () => this.publishCommittedResult(result.execution_ref));
        } catch (error) {
          round.rows.splice(index, 1, previous);
          throw error;
        } finally {
          this.beforeCommitProjection = null;
        }
      } else this.publishCommittedResult(result.execution_ref);
    } catch {
      if (rejectedCandidate.candidate_revision === candidateRevision) {
        rejectedCandidate.status = "failed";
        rejectedCandidate.rejection_reason = "单条重生流程失败。";
      }
      await this.failOperation(session, epoch, [round], "单条重生流程失败。");
    }
  }

  private async runRounds(
    session: GenerationSession,
    epoch: OperationContext,
  ): Promise<void> {
    for (
      let roundIndex = 1;
      roundIndex <= session.target_rounds;
      roundIndex += 1
    ) {
      if (!this.isCurrentOperation(session, epoch) || session.stop_requested)
        break;
      let round = session.rounds.at(roundIndex - 1);
      if (!round) {
        if (!this.hasSessionCapacity(session, 4_096)) {
          session.cache_limit_reached = true;
          session.last_error = SESSION_CAPACITY_ERROR;
          break;
        }
        round = this.createRound(roundIndex);
        session.rounds.push(round);
        this.refreshRoundAccounting(session, round);
        this.touch();
        this.emit();
      }
      await this.processRound(session, round, epoch, roundIndex === 1 ? epoch.firstRoundDraftRevision : undefined);
      this.refreshRoundAccounting(session, round);
      if (
        round.status !== "accepted" ||
        session.cache_limit_reached ||
        this.hasActiveTaskForEpoch(epoch)
      )
        break;
    }
    if (
      this.isCurrentOperation(session, epoch) &&
      session.phase !== "stopping"
    ) {
      this.finishSessionIfIdle(session, epoch);
    }
  }

  private async processRound(
    session: GenerationSession,
    round: RoundState,
    epoch: OperationContext,
    expectedDraftRevision?: number,
  ): Promise<void> {
    if (!this.isCurrentOperation(session, epoch)) return;
    round.status = "running";
    delete round.last_error;
    this.touch();
    this.emit();
    const rows = sortRowEntries(session.template.row_axis);
    const candidateRevisions = Object.fromEntries(
      rows.map((row) => {
        const revision =
          (recordValue(round.candidate_revisions, row.row_entry_id) ?? 0) + 1;
        round.candidate_revisions = recordWithValue(
          round.candidate_revisions,
          row.row_entry_id,
          revision,
        );
        return [row.row_entry_id, revision];
      }),
    );
    if (session.stop_requested) {
      round.status = "stopped";
      return;
    }
    const externalTaskRef = this.createRequestId();
    const attempt: RoundAttempt = {
      attempt_index: round.attempts.length + 1,
      kind: "generation",
      external_task_ref: externalTaskRef,
      business_object_id: `round:${round.round_id}`,
      source_revision: session.template.template_revision,
      status: "submitted",
    };
    round.attempts.push(attempt);
    const taskDefinition = buildBatchPrompt({
      template: session.template,
      rows,
      extraPrompt: session.extra_prompt,
      generationSessionId: session.generation_session_id,
      roundId: round.round_id,
      roundIndex: round.round_index,
    });
    const submitRequest = this.createSubmitRequest(
      externalTaskRef,
      taskDefinition,
    );
    let task: WorkbenchTaskRef | null = null;
    try {
      await this.durable?.beforeSubmit(submitRequest, this.getSnapshot(), expectedDraftRevision);
      const acknowledgement = await this.workbench.taskSubmit(submitRequest);
      if (!this.isCurrentOperation(session, epoch)) {
        if (
          epoch.cancelOnSupersede &&
          acknowledgement.admitted &&
          acknowledgement.execution_ref
        )
          void this.cancelTaskBestEffort({
            execution_ref: acknowledgement.execution_ref,
          });
        return;
      }
      if (!acknowledgement.admitted || !acknowledgement.execution_ref) {
        attempt.status = "failed";
        round.status = "failed";
        round.last_error = this.submitFailureMessage(acknowledgement.error);
        return;
      }
      task = { execution_ref: acknowledgement.execution_ref };
      attempt.execution_ref = task.execution_ref;
      attempt.status = "pending";
      this.startDeliveryTiming(task.execution_ref);
      this.setActiveTask(task, epoch);
      this.touch();
      this.emit();
      const outcome = await this.pollUntilTerminal(task, session, epoch);
      if (
        !this.isCurrentOperation(session, epoch) ||
        outcome.state === "superseded"
      )
        return;
      if (outcome.state === "unresolved") {
        this.recordValidationOutcome(task.execution_ref, "unresolved");
        if (this.durable) {
          this.retainUnconfirmedDelivery(session, round, outcome.code);
          return;
        }
        attempt.status = "interrupted";
        round.status = "failed";
        round.last_error = `工作台结果尚未确认（${outcome.code}），已保留原任务引用。`;
        session.last_error = round.last_error;
        return;
      }
      if (outcome.report.terminal_disposition !== "completed") {
        this.recordValidationOutcome(task.execution_ref, "not_applicable");
        this.markUnavailableRequestAssets(
          outcome.report.errors[0],
          submitRequest,
        );
        attempt.status =
          outcome.report.terminal_disposition === "cancelled"
            ? "cancelled"
            : "failed";
        round.status = session.stop_requested ? "stopped" : "failed";
        round.last_error = this.terminalFailureMessage(outcome.report);
        await this.ackTerminalReport(outcome.report, "accepted");
        return;
      }
      if (session.stop_requested) {
        this.recordValidationOutcome(task.execution_ref, "not_applicable");
        attempt.status = "cancelled";
        round.status = "stopped";
        await this.ackTerminalReport(
          outcome.report,
          "dropped",
          "用户已停止生成，组件未采用竞争完成的结果。",
        );
        return;
      }
      const validation = validateBatchResponse({
        raw: outcome.report.result_summary,
        template: session.template,
        generationSessionId: session.generation_session_id,
        roundId: round.round_id,
        roundIndex: round.round_index,
        candidateRevisions,
      });
      if (!validation.ok) {
        const capacityRejected = isCapacityFailure(validation);
        this.recordValidationOutcome(task.execution_ref, capacityRejected ? "capacity_rejected" : "invalid");
        attempt.status = capacityRejected ? "failed" : "invalid";
        attempt.validation_codes = validation.issues
          .map((item) => item.code)
          .slice(0, 12);
        round.status = capacityRejected ? "failed" : "validation_failed";
        round.last_error = capacityRejected ? SESSION_CAPACITY_ERROR : TABLE_STRUCTURE_ERROR;
        await this.ackTerminalReport(
          outcome.report,
          "dropped",
          round.last_error,
        );
        return;
      }
      if (!this.canReplaceRoundRows(session, round, validation.rows)) {
        this.recordValidationOutcome(task.execution_ref, "capacity_rejected");
        attempt.status = "failed";
        round.status = "failed";
        round.last_error = SESSION_CAPACITY_ERROR;
        session.cache_limit_reached = true;
        session.last_error = SESSION_CAPACITY_ERROR;
        await this.ackTerminalReport(
          outcome.report,
          "dropped",
          SESSION_CAPACITY_ERROR,
        );
        return;
      }
      if (this.durable) this.beforeCommitProjection = this.captureSnapshot();
      attempt.status = "succeeded";
      this.recordValidationOutcome(task.execution_ref, "valid");
      const previous = round.rows;
      round.rows = validation.rows;
      round.status = "accepted";
      delete round.last_error;
      delete session.last_error;
      this.touch();
      const executionRef = task.execution_ref;
      if (!this.durable) this.publishCommittedResult(executionRef);
      try {
        await this.ackTerminalReport(outcome.report, "accepted", undefined,
          this.durable ? () => this.publishCommittedResult(executionRef) : undefined);
      } catch (error) {
        round.rows = previous;
        throw error;
      } finally {
        this.beforeCommitProjection = null;
      }
    } catch (error) {
      if (!this.isCurrentOperation(session, epoch)) return;
      this.markUnavailableRequestAssets(error, submitRequest);
      attempt.status = "failed";
      round.status = session.stop_requested ? "stopped" : "failed";
      round.last_error = this.submitFailureMessage(error);
    } finally {
      if (task) this.clearActiveTask(task, epoch);
      if (this.isCurrentOperation(session, epoch)) {
        this.touch();
        this.emit();
      }
    }
  }

  private async processSingleRow(
    session: GenerationSession,
    round: RoundState,
    rowEntry: ReturnType<typeof sortRowEntries>[number],
    candidateRevision: number,
    rejectionReason: string,
    epoch: OperationContext,
  ): Promise<SingleRowProcessResult> {
    if (!this.isCurrentOperation(session, epoch))
      return { state: "superseded" };
    if (session.stop_requested) return { state: "stopped" };
    const externalTaskRef = this.createRequestId();
    const attempt: RoundAttempt = {
      attempt_index: round.attempts.length + 1,
      kind: "generation",
      external_task_ref: externalTaskRef,
      business_object_id: `row:${round.round_id}:${rowEntry.row_entry_id}:${candidateRevision}`,
      source_revision: session.template.template_revision,
      status: "submitted",
    };
    round.attempts.push(attempt);
    const taskDefinition = buildSingleRowPrompt({
      template: session.template,
      row: rowEntry,
      extraPrompt: session.extra_prompt,
      generationSessionId: session.generation_session_id,
      roundId: round.round_id,
      roundIndex: round.round_index,
      candidateRevision,
      rejectionReason,
    });
    const submitRequest = this.createSubmitRequest(
      externalTaskRef,
      taskDefinition,
    );
    let task: WorkbenchTaskRef | null = null;
    try {
      await this.durable?.beforeSubmit(submitRequest, this.getSnapshot());
      const acknowledgement = await this.workbench.taskSubmit(submitRequest);
      if (!this.isCurrentOperation(session, epoch)) {
        if (
          epoch.cancelOnSupersede &&
          acknowledgement.admitted &&
          acknowledgement.execution_ref
        )
          void this.cancelTaskBestEffort({
            execution_ref: acknowledgement.execution_ref,
          });
        return { state: "superseded" };
      }
      if (!acknowledgement.admitted || !acknowledgement.execution_ref) {
        attempt.status = "failed";
        return {
          state: "failed",
          message: this.submitFailureMessage(acknowledgement.error),
        };
      }
      task = { execution_ref: acknowledgement.execution_ref };
      attempt.execution_ref = task.execution_ref;
      attempt.status = "pending";
      this.startDeliveryTiming(task.execution_ref);
      this.setActiveTask(task, epoch);
      this.touch();
      this.emit();
      const outcome = await this.pollUntilTerminal(task, session, epoch);
      if (
        !this.isCurrentOperation(session, epoch) ||
        outcome.state === "superseded"
      ) {
        return { state: "superseded" };
      }
      if (outcome.state === "unresolved") {
        this.recordValidationOutcome(task.execution_ref, "unresolved");
        if (this.durable) {
          this.retainUnconfirmedDelivery(session, round, outcome.code);
          return { state: "unconfirmed" };
        }
        attempt.status = "interrupted";
        session.last_error = `工作台结果尚未确认（${outcome.code}），已保留原任务引用。`;
        return { state: "failed", message: session.last_error };
      }
      if (session.stop_requested) {
        this.recordValidationOutcome(task.execution_ref, "not_applicable");
        attempt.status = "cancelled";
        await this.ackTerminalReport(
          outcome.report,
          outcome.report.terminal_disposition === "completed"
            ? "dropped"
            : "accepted",
          outcome.report.terminal_disposition === "completed"
            ? "用户已停止生成，组件未采用竞争完成的结果。"
            : undefined,
        );
        return { state: "stopped" };
      }
      if (outcome.report.terminal_disposition !== "completed") {
        this.recordValidationOutcome(task.execution_ref, "not_applicable");
        this.markUnavailableRequestAssets(
          outcome.report.errors[0],
          submitRequest,
        );
        attempt.status =
          outcome.report.terminal_disposition === "cancelled"
            ? "cancelled"
            : "failed";
        const message = this.terminalFailureMessage(outcome.report);
        await this.ackTerminalReport(outcome.report, "accepted");
        return { state: "failed", message };
      }
      const validation = validateSingleRowResponse({
        raw: outcome.report.result_summary,
        template: session.template,
        generationSessionId: session.generation_session_id,
        roundId: round.round_id,
        roundIndex: round.round_index,
        rowEntryId: rowEntry.row_entry_id,
        candidateRevision,
      });
      if (!validation.ok || !validation.rows[0]) {
        const capacityRejected = isCapacityFailure(validation);
        this.recordValidationOutcome(task.execution_ref, capacityRejected ? "capacity_rejected" : "invalid");
        attempt.status = capacityRejected ? "failed" : "invalid";
        attempt.validation_codes = validation.ok
          ? []
          : validation.issues.map((item) => item.code).slice(0, 8);
        const message = capacityRejected ? SESSION_CAPACITY_ERROR : ROW_STRUCTURE_ERROR;
        await this.ackTerminalReport(outcome.report, "dropped", message);
        return { state: "failed", message };
      }
      attempt.status = "succeeded";
      this.recordValidationOutcome(task.execution_ref, "valid");
      delete session.last_error;
      if (!this.durable) await this.ackTerminalReport(outcome.report, "accepted");
      return {
        state: "succeeded",
        row: validation.rows[0],
        execution_ref: task.execution_ref,
        ...(this.durable ? { report: outcome.report } : {}),
      };
    } catch (error) {
      if (!this.isCurrentOperation(session, epoch))
        return { state: "superseded" };
      this.markUnavailableRequestAssets(error, submitRequest);
      attempt.status = "failed";
      return { state: "failed", message: this.submitFailureMessage(error) };
    } finally {
      if (task) this.clearActiveTask(task, epoch);
    }
  }

  private async pollUntilTerminal(
    task: WorkbenchTaskRef,
    session: GenerationSession,
    epoch: OperationContext,
  ): Promise<PollingOutcome> {
    while (true) {
      if (!this.isCurrentOperation(session, epoch)) {
        return { state: "superseded" };
      }
      try {
        const response = await this.retryTransport(
          async () => {
            this.updateDeliveryTiming(task.execution_ref, (timing) => {
              timing.poll_count += 1;
            });
            const result = await this.workbench.taskGet(task);
            if (result.error && result.disposition !== "not_found")
              throw result.error;
            return result;
          },
          () => this.isCurrentOperation(session, epoch),
        );
        if (!this.isCurrentOperation(session, epoch))
          return { state: "superseded" };
        if (response.disposition === "not_found" || !response.task) {
          return { state: "unresolved", code: "task_not_found" };
        }
        if (response.task.lifecycle_state === "terminal") {
          this.updateDeliveryTiming(task.execution_ref, (timing) => {
            timing.terminal_first_observed_at ??= this.now();
          });
          const report = await this.pullTerminalReport(
            task.execution_ref,
            () =>
              this.isCurrentOperation(session, epoch) ||
              epoch.cancelOnSupersede,
          );
          if (!this.isCurrentOperation(session, epoch)) {
            if (report && epoch.cancelOnSupersede) {
              void this.ackTerminalReport(
                report,
                "dropped",
                "组件已进入新一代，旧任务结果不会写入新会话。",
              );
            }
            return { state: "superseded" };
          }
          return report
            ? { state: "terminal", result: response.task, report }
            : { state: "unresolved", code: "terminal_report_unavailable" };
        }
      } catch (error) {
        return {
          state: "unresolved",
          code: this.errorCode(error) ?? "poll_unavailable",
        };
      }
      if (this.pollDelayMs > 0) await this.wait(this.pollDelayMs);
    }
  }

  private finishSessionIfIdle(
    session: GenerationSession,
    epoch: OperationContext,
  ): void {
    if (
      !this.isCurrentOperation(session, epoch) ||
      session.phase === "stopping" ||
      this.hasActiveTaskForEpoch(epoch)
    )
      return;
    if (this.durable && session.rounds.some((round) => round.attempts.some((attempt) =>
      attempt.status === "submitted" || attempt.status === "pending"))) {
      this.emit();
      return;
    }
    for (const round of session.rounds) {
      if (round.status === "planned")
        round.status = session.stop_requested ? "stopped" : "failed";
    }
    const expectedRowIds = new Set(
      session.template.row_axis.entries.map((entry) => entry.row_entry_id),
    );
    const allRoundsAccepted =
      session.rounds.length === session.target_rounds &&
      session.rounds.every(
        (round) =>
          round.status === "accepted" &&
          round.rows.length === expectedRowIds.size &&
          round.rows.every(
            (row) =>
              row.status === "valid" && expectedRowIds.has(row.row_entry_id),
          ),
      );
    if (session.stop_requested) session.phase = "stopped";
    else
      session.phase = allRoundsAccepted
        ? "completed"
        : "completed_with_failures";
    if (session.phase === "completed_with_failures") {
      session.last_error ??=
        session.rounds.find((round) => round.last_error)?.last_error ??
        "本次生成未全部完成，已接收结果仍保留。";
    }
    this.touch();
    this.emit();
  }

  private retainUnconfirmedDelivery(session: GenerationSession, round: RoundState, code: string): void {
    // An inconclusive read is not a cancellation or a terminal result. The durable owner still holds this Task.
    round.last_error = `工作台结果尚未确认（${code}）。`;
    session.last_error = round.last_error;
    this.touch();
    this.emit();
  }

  private async failOperation(
    session: GenerationSession,
    epoch: OperationContext,
    rounds: RoundState[],
    message: string,
  ): Promise<void> {
    if (!this.isCurrentOperation(session, epoch)) return;
    const task = this.activeTaskEpoch === epoch.epoch ? this.activeTask : null;
    if (task) this.clearActiveTask(task, epoch);
    for (const round of rounds) {
      round.status = "failed";
      round.last_error = message;
    }
    session.last_error = message;
    this.touch();
    this.emit();
  }

  private createRound(roundIndex: number): RoundState {
    return {
      round_id: this.idFactory.next("round"),
      round_index: roundIndex,
      status: "planned",
      attempts: [],
      attempt_history: [],
      rows: [],
      rejected_rows: [],
      candidate_revisions: {},
    };
  }

  private hasSessionCapacity(
    session: GenerationSession,
    additionalBytes: number,
  ): boolean {
    return (
      this.accountedSessionBytes(session) + additionalBytes <=
      SESSION_CACHE_LIMIT_BYTES
    );
  }

  private canReplaceRoundRows(
    session: GenerationSession,
    round: RoundState,
    rows: GeneratedRow[],
  ): boolean {
    const projected: RoundState = {
      ...round,
      status: "accepted",
      rows,
    };
    delete projected.last_error;
    return this.projectedRoundFits(session, round, projected);
  }

  private canReplaceSingleRow(
    session: GenerationSession,
    round: RoundState,
    current: GeneratedRow,
    replacement: GeneratedRow,
  ): boolean {
    if (!round.rows.some((row) => row === current)) return false;
    const projected: RoundState = {
      ...round,
      status: "accepted",
      rows: round.rows.map((row) => (row === current ? replacement : row)),
    };
    delete projected.last_error;
    return this.projectedRoundFits(session, round, projected);
  }

  private resetSessionAccounting(session: GenerationSession | null): void {
    this.accountedSession = session;
    this.accountedSessionBaseBytes = 0;
    this.accountedRoundBytes = 0;
    this.accountedRoundSizes.clear();
    if (!session) return;
    this.accountedSessionBaseBytes = this.serializedBytes({
      ...session,
      rounds: [],
    });
    for (const round of session.rounds) {
      const bytes = this.serializedBytes(round);
      this.accountedRoundSizes.set(round.round_id, bytes);
      this.accountedRoundBytes += bytes;
    }
  }

  private refreshAllRoundAccounting(session: GenerationSession): void {
    this.resetSessionAccounting(session);
  }

  private refreshRoundAccounting(
    session: GenerationSession,
    round: RoundState,
  ): void {
    if (this.accountedSession !== session) this.resetSessionAccounting(session);
    const previous = this.accountedRoundSizes.get(round.round_id) ?? 0;
    const next = this.serializedBytes(round);
    this.accountedRoundSizes.set(round.round_id, next);
    this.accountedRoundBytes += next - previous;
  }

  private accountedSessionBytes(session: GenerationSession): number {
    if (this.accountedSession !== session) this.resetSessionAccounting(session);
    const separators = Math.max(0, this.accountedRoundSizes.size - 1);
    return (
      this.accountedSessionBaseBytes +
      this.accountedRoundBytes +
      separators +
      SESSION_CACHE_METADATA_HEADROOM_BYTES
    );
  }

  private projectedRoundFits(
    session: GenerationSession,
    round: RoundState,
    projectedRound: RoundState,
  ): boolean {
    const currentBytes = this.accountedSessionBytes(session);
    const previous =
      this.accountedRoundSizes.get(round.round_id) ??
      this.serializedBytes(round);
    const projected = this.serializedBytes(projectedRound);
    if (currentBytes - previous + projected <= SESSION_CACHE_LIMIT_BYTES) return true;
    // Growth headroom is not a verdict on a concrete delivery near the native limit.
    return this.serializedBytes({
      ...session,
      rounds: session.rounds.map((item) => item === round ? projectedRound : item),
    }) <= SESSION_CACHE_LIMIT_BYTES;
  }

  private serializedBytes(value: unknown): number {
    return new TextEncoder().encode(JSON.stringify(value)).byteLength;
  }

  private beginOperation(firstRoundDraftRevision?: number): OperationContext {
    if (this.detached) throw new Error("inspiration_controller_detached");
    this.operationEpoch += 1;
    const operation = { epoch: this.operationEpoch, firstRoundDraftRevision, cancelOnSupersede: false };
    this.currentOperation = operation;
    return operation;
  }

  private isCurrentOperation(
    session: GenerationSession,
    epoch: OperationContext,
  ): boolean {
    return (
      !this.detached &&
      this.session === session &&
      this.operationEpoch === epoch.epoch
    );
  }

  private setActiveTask(task: WorkbenchTaskRef, epoch: OperationContext): void {
    this.activeTask = task;
    this.activeTaskEpoch = epoch.epoch;
  }

  private startDeliveryTiming(executionRef: string): void {
    this.deliveryTiming = {
      execution_ref: executionRef,
      terminal_first_observed_at: null,
      poll_count: 0,
      pull_started_at: null,
      pull_completed_at: null,
      pull_retry_count: 0,
      validation_outcome: "not_started",
      result_state_committed_at: null,
      result_state_emitted_at: null,
      ack_started_at: null,
      ack_completed_at: null,
      ack_retry_count: 0,
      ack_committed: false,
    };
  }

  private updateDeliveryTiming(
    executionRef: string,
    update: (timing: DeliveryTimingSummary) => void,
  ): void {
    if (this.deliveryTiming?.execution_ref !== executionRef) return;
    update(this.deliveryTiming);
  }

  private recordValidationOutcome(
    executionRef: string,
    outcome: DeliveryValidationOutcome,
  ): void {
    this.updateDeliveryTiming(executionRef, (timing) => {
      timing.validation_outcome = outcome;
    });
  }

  private recordResultStateCommitted(executionRef: string): void {
    this.updateDeliveryTiming(executionRef, (timing) => {
      timing.result_state_committed_at = this.now();
    });
  }

  private recordResultStateEmitted(executionRef: string): void {
    this.updateDeliveryTiming(executionRef, (timing) => {
      timing.result_state_emitted_at = this.now();
    });
  }

  private publishCommittedResult(executionRef: string): void {
    this.beforeCommitProjection = null;
    this.recordResultStateCommitted(executionRef);
    this.recordResultStateEmitted(executionRef);
    this.emit();
  }

  private hasActiveTaskForEpoch(epoch: OperationContext): boolean {
    return this.activeTaskEpoch === epoch.epoch && this.activeTask !== null;
  }

  private clearActiveTask(
    task: WorkbenchTaskRef,
    epoch: OperationContext,
  ): void {
    if (
      this.activeTaskEpoch === epoch.epoch &&
      this.activeTask?.execution_ref === task.execution_ref
    ) {
      this.activeTask = null;
      this.activeTaskEpoch = null;
    }
  }

  private markUnavailableRequestAssets(
    error: unknown,
    request: WorkbenchTaskRequest,
  ): void {
    if (!this.isAssetBindingUnavailableError(error)) return;
    const bindings = request.asset_bindings;
    if (!Array.isArray(bindings)) return;
    for (const binding of bindings) {
      const assetId = (binding as { asset_id?: unknown }).asset_id;
      if (typeof assetId === "string" && assetId.length > 0) {
        this.reattachRequiredAssetIds.add(assetId);
      }
    }
  }

  private isAssetBindingUnavailableError(error: unknown): boolean {
    const values: string[] = [];
    if (error instanceof Error) values.push(error.message);
    if (typeof error === "string") values.push(error);
    if (typeof error === "object" && error !== null) {
      const envelope = error as {
        cause_code?: unknown;
        code?: unknown;
        message?: unknown;
        message_key?: unknown;
      };
      if (typeof envelope.code === "string") values.push(envelope.code);
      if (typeof envelope.cause_code === "string")
        values.push(envelope.cause_code);
      if (typeof envelope.message === "string") values.push(envelope.message);
      if (typeof envelope.message_key === "string")
        values.push(envelope.message_key);
    }
    return values.some((value) =>
      /(?:asset|handle).*(?:unavailable|expired|scope)|scope.*(?:asset|handle)/iu.test(
        value,
      ),
    );
  }

  private referencedAssetIds(): string[] {
    const assetIds = new Set<string>();
    const collect = (richDocument: RichDocument) => {
      for (const part of richDocument.parts) {
        if (part.kind === "image" && "binding" in part) {
          assetIds.add(part.asset_ref);
        }
      }
    };
    collect(this.extraPrompt);
    for (const field of this.template.fields) collect(field.explanation);
    return [...assetIds];
  }

  private pruneReattachRequiredAssets(): void {
    const referenced = new Set(this.referencedAssetIds());
    for (const assetId of this.reattachRequiredAssetIds) {
      if (!referenced.has(assetId))
        this.reattachRequiredAssetIds.delete(assetId);
    }
  }

  private async cancelTaskBestEffort(task: WorkbenchTaskRef): Promise<void> {
    const request = {
      execution_ref: task.execution_ref,
      caller_idempotency_key: `cancel:${task.execution_ref.slice(5, 37)}`,
      reason: "灵感组件已结束或清空本次生成，不再接收该任务结果。",
    };
    try {
      await this.retryTransport(async () => {
        const response = await this.workbench.taskCancel(request);
        if (response.error && response.disposition !== "not_found")
          throw response.error;
      });
    } catch (error) {
      this.onDeliveryWarning(
        `旧任务取消未确认（${this.errorCode(error) ?? "cancel_unavailable"}，${task.execution_ref}）。组件已清空，工作台任务可能仍在运行。`,
      );
    }
  }

  private createSubmitRequest(
    externalTaskRef: string,
    request: WorkbenchPromptRequest,
  ): WorkbenchTaskRequest {
    return {
      caller_idempotency_key: externalTaskRef,
      external_task_ref: externalTaskRef,
      goal: request.goal,
      acceptance_contract: request.acceptance_contract,
      context: request.context,
      asset_bindings: request.asset_bindings,
      business_input: request.business_input,
    };
  }

  private submitFailureMessage(error: unknown): string {
    const code = this.errorCode(error);
    if (code === "inspiration.revision_conflict") return "草稿或结果已变化，请核对后再生成。";
    return code === null ? "工作台拒绝了提交。" : `工作台拒绝提交（${code}）。`;
  }

  private terminalFailureMessage(report: WorkbenchTerminalReport): string {
    return (
      report.errors[0]?.sanitized_summary ??
      `工作台任务${report.terminal_disposition}。`
    );
  }

  private async pullTerminalReport(
    executionRef: string,
    isCurrent: () => boolean,
  ): Promise<WorkbenchTerminalReport | null> {
    this.updateDeliveryTiming(executionRef, (timing) => {
      timing.pull_started_at ??= this.now();
    });
    let attempts = 0;
    try {
      return await this.retryTransport(async () => {
        attempts += 1;
        this.updateDeliveryTiming(executionRef, (timing) => {
          timing.pull_retry_count = Math.max(0, attempts - 1);
        });
        const response = await this.workbench.terminalReportPull({
          execution_ref: executionRef,
          limit: 1,
        });
        const report = response.reports.find(
          (item) => item.execution_ref === executionRef,
        );
        if (!report)
          throw { code: "terminal_report_unavailable", retryable: true };
        return report;
      }, isCurrent);
    } finally {
      this.updateDeliveryTiming(executionRef, (timing) => {
        timing.pull_completed_at = this.now();
      });
    }
  }

  private async ackTerminalReport(
    report: WorkbenchTerminalReport,
    disposition: "accepted" | "dropped",
    reason?: string,
    onDurableCommit?: () => void,
  ): Promise<void> {
    const request = {
      caller_idempotency_key: `ack:${report.report_ref.slice(-64)}`,
      report_ref: report.report_ref,
      disposition,
      ...(disposition === "dropped"
        ? { reason: reason ?? "组件无法接收该结果。" }
        : {}),
    };
    await this.durable?.beforeAck(report, disposition, "reason" in request ? request.reason : undefined, this.captureSnapshot());
    onDurableCommit?.();
    this.updateDeliveryTiming(report.execution_ref, (timing) => {
      timing.ack_started_at ??= this.now();
    });
    let attempts = 0;
    try {
      await this.retryTransport(async () => {
        attempts += 1;
        this.updateDeliveryTiming(report.execution_ref, (timing) => {
          timing.ack_retry_count = Math.max(0, attempts - 1);
        });
        const response = await this.workbench.terminalReportAck(request);
        if (response.error) throw response.error;
        if (!response.acknowledged)
          throw { code: "terminal_ack_unconfirmed", retryable: true };
        this.updateDeliveryTiming(report.execution_ref, (timing) => {
          timing.ack_committed = true;
        });
      });
    } catch (error) {
      this.onDeliveryWarning(
        `任务回执未确认（${this.errorCode(error) ?? "ack_unavailable"}，${report.execution_ref}）。本轮结果处理不变，工作台仍保留待确认回执。`,
      );
    } finally {
      this.updateDeliveryTiming(report.execution_ref, (timing) => {
        timing.ack_completed_at = this.now();
      });
    }
  }

  // Retry only the same transport operation, never submit or regenerate a task.
  // These pending calls are memory-only and cannot block a fresh generation.
  private async retryTransport<T>(
    operation: () => Promise<T>,
    isCurrent: () => boolean = () => true,
  ): Promise<T> {
    for (let attempt = 1; ; attempt += 1) {
      try {
        return await operation();
      } catch (error) {
        const nonRetryable =
          typeof error === "object" &&
          error !== null &&
          "retryable" in error &&
          error.retryable === false;
        if (attempt >= TRANSPORT_ATTEMPTS || nonRetryable || originalTaskAuthorityLost(this.errorCode(error)) || !isCurrent())
          throw error;
        await this.wait(TRANSPORT_RETRY_DELAY_MS * attempt);
        if (!isCurrent()) throw error;
      }
    }
  }

  private errorCode(error: unknown): string | null {
    if (typeof error === "object" && error !== null) {
      const envelope = error as { code?: unknown };
      if (
        typeof envelope.code === "string" &&
        /^[a-zA-Z0-9_.:-]{1,160}$/u.test(envelope.code)
      ) {
        return envelope.code;
      }
    }
    if (
      typeof error === "string" &&
      /^llm\.[a-zA-Z0-9_.:-]{1,156}$/u.test(error)
    )
      return error;
    return null;
  }

  private requireSession(): GenerationSession {
    if (!this.session) throw new Error("当前还没有生成会话。");
    return this.session;
  }

  private touch(): void {
    if (this.session) this.session.updated_at = this.now();
  }

  private emit(): void {
    if (this.listeners.size === 0) return;
    const snapshot = this.getListenerSnapshot();
    for (const listener of this.listeners) listener(snapshot);
  }

  private getListenerSnapshot(): ComponentSnapshot {
    if (this.durable) return this.getSnapshot();
    return {
      template: this.template,
      extra_prompt: this.extraPrompt,
      rounds_input: this.session?.target_rounds ?? 5,
      session: this.session,
      active_execution_ref: this.activeTask?.execution_ref ?? null,
      delivery_timing: this.deliveryTiming,
      reattach_required_asset_ids: [...this.reattachRequiredAssetIds].sort(),
    };
  }
}
