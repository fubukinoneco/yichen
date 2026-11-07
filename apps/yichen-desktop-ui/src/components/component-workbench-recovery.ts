import type {
  ComponentLlmWorkbenchHandle,
  ComponentWorkbenchTaskListResponse,
  ComponentWorkbenchTaskSummary,
  ComponentWorkbenchTerminalReport,
  ComponentWorkbenchReadiness,
} from "../platform/component-llm-workbench-runtime.js";
import type { ComponentWorkbenchRemoteAdmissionSummary } from "../platform/component-workbench-remote-recovery.js";
import { DesktopRuntimeError } from "../core/desktop-runtime-error.js";
import { runtimeErrorText } from "../core/runtime-error-text.js";

type RecoveryTool = Pick<ComponentLlmWorkbenchHandle,
  "taskList" | "taskGet" | "taskCancel" | "terminalReportPull" | "terminalReportAck" | "subscribeReadiness">;

export type ComponentRecoveryRow = Readonly<{
  executionRef: string;
  task: ComponentWorkbenchTaskSummary | null;
  admission: ComponentWorkbenchRemoteAdmissionSummary | null;
}>;

export type ComponentRecoverySnapshot = Readonly<{
  phase: "idle" | "loading" | "waiting" | "ready" | "failed";
  rows: readonly ComponentRecoveryRow[];
  nextCursor: string | null;
  sourceIncomplete: boolean;
  busy: boolean;
  selectedRef: string | null;
  report: ComponentWorkbenchTerminalReport | null;
  error: string | null;
  errorCode: string | null;
  errorTraceId: string | null;
}>;

class RecoveryPageError extends Error {}

const emptySnapshot = (): ComponentRecoverySnapshot => ({ phase: "idle", rows: [], nextCursor: null,
  sourceIncomplete: false, busy: false, selectedRef: null, report: null,
  error: null, errorCode: null, errorTraceId: null });

const transientReadCodes = new Set([
  "llm.workbench.not_ready", "llm.workbench.runtime_not_ready",
  "llm.workbench.runtime_not_started", "llm.workbench.runtime_unavailable",
]);

const originalRef = (value: unknown): value is string =>
  typeof value === "string" && /^task:[a-f0-9]{64}$/.test(value);

function admissionSummary(value: unknown): value is ComponentWorkbenchRemoteAdmissionSummary {
  if (typeof value !== "object" || value === null) return false;
  const record: Record<string, unknown> = Object.fromEntries(Object.entries(value));
  const display = record.display;
  const error = record.error;
  return record.schema_version === "2.0" && record.operation === "llm.task.admission-status.result"
    && record.task_port_ref === "port:llm-workbench-remote-component-v2" && originalRef(record.execution_ref)
    && typeof record.caller_idempotency_key === "string" && /^[!-~]{1,200}$/.test(record.caller_idempotency_key)
    && ["current", "historical", "unavailable", "unknown", "not_found"].includes(String(record.state))
    && ["not_attempted", "attempted", "submitted", "unknown"].includes(String(record.dispatch_phase))
    && (record.worker_submitted === null || typeof record.worker_submitted === "boolean")
    && (error === null || (typeof error === "object" && "code" in error && typeof error.code === "string"
      && "message" in error && typeof error.message === "string" && "retryable" in error && typeof error.retryable === "boolean"))
    && (display === null || (typeof display === "object" && "display_title" in display && typeof display.display_title === "string"
      && "display_name" in display && typeof display.display_name === "string"
      && "display_locale" in display && typeof display.display_locale === "string"));
}

export function componentRecoveryPage(page: ComponentWorkbenchTaskListResponse) {
  if (page.schema_version !== "2.0" || page.operation !== "llm.task.list.result"
    || !Array.isArray(page.tasks) || page.tasks.length > 25
    || !(page.next_cursor === null || /^cursor:[a-f0-9]{64}:[a-f0-9]{64}$/.test(page.next_cursor))) {
    throw new RecoveryPageError("任务来源返回了无效恢复页");
  }
  const rows = new Map<string, ComponentRecoveryRow>();
  for (const task of page.tasks) {
    if (!originalRef(task.execution_ref)) throw new RecoveryPageError("原任务引用无效");
    rows.set(task.execution_ref, { executionRef: task.execution_ref, task, admission: null });
  }
  let sourceIncomplete = false;
  if ("admissions" in page || "source_incomplete" in page) {
    if (!("admissions" in page) || !Array.isArray(page.admissions) || page.admissions.length > 25
      || !("source_incomplete" in page) || typeof page.source_incomplete !== "boolean") {
      throw new RecoveryPageError("任务来源返回了无效受理信息");
    }
    sourceIncomplete = page.source_incomplete;
    for (const value of page.admissions) {
      if (!admissionSummary(value)) throw new RecoveryPageError("任务来源返回了无效受理信息");
      rows.set(value.execution_ref, { executionRef: value.execution_ref,
        task: rows.get(value.execution_ref)?.task ?? null, admission: value });
    }
  }
  if (rows.size > 25) throw new RecoveryPageError("恢复页超出原来源预算");
  return { rows: [...rows.values()], nextCursor: page.next_cursor, sourceIncomplete };
}

export class ComponentWorkbenchRecovery {
  private snapshot: ComponentRecoverySnapshot = emptySnapshot();
  private readonly listeners = new Set<() => void>();
  private pending: Promise<void> | null = null;
  private started = false;
  private starting: Promise<void> | null = null;
  private closed = false;
  private epoch = 0;
  private session = 0;
  private views = 0;
  private stopReadiness: (() => void) | null = null;
  private readiness: ComponentWorkbenchReadiness | null = null;
  private retryAfterRevision: number | null = null;
  private automaticReadBlocked = false;
  private sourceChanged = false;
  private readStarted = false;

  constructor(private readonly tool: RecoveryTool,
    private readonly source: Readonly<{ personId?: string | undefined; workspaceId?: string | undefined }> = {}) {}

  matchesSource(personId: string | undefined, workspaceId: string | undefined): boolean {
    return this.source.personId === personId && this.source.workspaceId === workspaceId;
  }

  readonly getSnapshot = () => this.snapshot;
  readonly subscribe = (listener: () => void) => {
    if (this.closed) return () => undefined;
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };

  start(): Promise<void> {
    if (this.closed) return Promise.resolve();
    if (this.started) return this.starting ?? this.pending ?? Promise.resolve();
    this.started = true;
    const session = ++this.session;
    const start = async () => {
      if (this.tool.subscribeReadiness !== undefined) {
        try {
          const stop = await this.tool.subscribeReadiness((edge) => {
            if (this.started && this.session === session) this.acceptReadiness(edge);
          });
          if (!this.started || this.closed || this.session !== session) { stop(); return; }
          this.stopReadiness = stop;
        } catch (error) {
          if (this.started && !this.closed && this.session === session) {
            this.automaticReadBlocked = true;
            this.publish({ ...this.snapshot, ...failure(error), phase: "failed", busy: false });
          }
          return;
        }
      }
      if (this.started && this.session === session) await this.refresh();
    };
    const starting = start().finally(() => { if (this.starting === starting) this.starting = null; });
    this.starting = starting;
    return starting;
  }

  attach(): () => void {
    this.views += 1;
    void this.start();
    let active = true;
    return () => {
      if (!active) return;
      active = false;
      this.views -= 1;
      if (this.views === 0) this.stop();
    };
  }

  stop(): void {
    this.started = false;
    this.session += 1;
    this.epoch += 1;
    this.stopReadiness?.();
    this.stopReadiness = null;
    this.pending = null;
    this.starting = null;
    this.readiness = null;
    this.retryAfterRevision = null;
    this.readStarted = false;
    this.publish(emptySnapshot());
  }

  refresh(): Promise<void> { return this.load(null); }

  nextPage(): Promise<void> {
    return this.snapshot.nextCursor === null ? Promise.resolve() : this.load(this.snapshot.nextCursor);
  }

  private load(cursor: string | null): Promise<void> {
    if (this.closed || this.sourceChanged) return Promise.resolve();
    if (this.pending !== null) return this.pending;
    if (this.snapshot.busy) return Promise.resolve();
    this.readStarted = true;
    const epoch = ++this.epoch;
    const revision = this.readiness?.revision ?? 0;
    this.retryAfterRevision = null;
    this.automaticReadBlocked = false;
    this.publish({ ...this.snapshot, phase: "loading", busy: true, error: null,
      errorCode: null, errorTraceId: null, selectedRef: null, report: null });
    const attempt = (async () => {
      try {
        const page = await this.tool.taskList({ limit: 25, cursor });
        if (!this.current(epoch)) return;
        const result = componentRecoveryPage(page);
        this.publish({ ...this.snapshot, ...result, phase: "ready", busy: false });
      } catch (error) {
        if (this.current(epoch)) {
          const transient = error instanceof DesktopRuntimeError && transientReadCodes.has(error.code);
          this.retryAfterRevision = transient ? revision : null;
          this.automaticReadBlocked = !transient;
          this.publish({ ...this.snapshot, ...failure(error), phase: transient ? "waiting" : "failed", busy: false });
        }
      }
    })();
    const pending = attempt.finally(() => {
      if (this.pending === pending) {
        this.pending = null;
        this.recoverAtReadyEdge();
      }
    });
    this.pending = pending;
    return pending;
  }

  private acceptReadiness(edge: ComponentWorkbenchReadiness): void {
    const previous = this.readiness;
    if (previous !== null && (edge.revision <= previous.revision || edge.generation < previous.generation)) return;
    if (previous !== null && edge.sourceCurrent === previous.sourceCurrent
      && edge.generation === previous.generation && edge.available === previous.available) return;
    this.readiness = edge;
    if (!edge.sourceCurrent) {
      this.sourceChanged = true;
      this.epoch += 1;
      this.pending = null;
      this.retryAfterRevision = null;
      this.publish({ ...emptySnapshot(), phase: "failed", error: "任务来源身份已切换，请重新打开组件",
        errorCode: "llm.workbench.identity_changed" });
      return;
    }
    if (this.sourceChanged) return;
    if ((previous !== null && edge.generation !== previous.generation)
      || (!edge.available && this.readStarted)) {
      this.epoch += 1;
      this.pending = null;
      this.retryAfterRevision = this.automaticReadBlocked ? null : edge.available ? previous?.revision ?? 0 : edge.revision;
      this.publish({ ...this.snapshot, rows: [], nextCursor: null, sourceIncomplete: false,
        selectedRef: null, report: null, busy: false, phase: this.automaticReadBlocked ? "failed" : "waiting" });
    }
    this.recoverAtReadyEdge();
  }

  private recoverAtReadyEdge(): void {
    const edge = this.readiness;
    if (!this.started || !this.readStarted || this.closed || this.sourceChanged || this.pending !== null || this.snapshot.busy
      || this.automaticReadBlocked || this.retryAfterRevision === null || edge === null
      || !edge.available || !edge.sourceCurrent || edge.revision <= this.retryAfterRevision) return;
    this.retryAfterRevision = null;
    void this.refresh();
  }

  inspect(executionRef: string): Promise<void> {
    return this.action(executionRef, async (epoch) => {
      const detail = await this.tool.taskGet({ execution_ref: executionRef });
      if (!this.current(epoch)) return;
      if (detail.execution_ref !== executionRef || (detail.task !== null && detail.task.execution_ref !== executionRef)) {
        throw new RecoveryPageError("原任务详情引用不一致");
      }
      if (detail.task !== null) this.publish({ ...this.snapshot, rows: this.snapshot.rows.map((row) =>
        row.executionRef === executionRef ? { ...row, task: detail.task } : row) });
      const delivery = await this.tool.terminalReportPull({ execution_ref: executionRef, limit: 1 });
      if (!this.current(epoch)) return;
      const report = delivery.reports[0] ?? null;
      if (delivery.reports.length > 1 || (report !== null && (report.execution_ref !== executionRef
        || report.schema_version !== "terminal-report.v1" || report.result_summary.length > 32768))) {
        throw new RecoveryPageError("原任务报告引用不一致");
      }
      this.publish({ ...this.snapshot, report, error: report === null && detail.task === null
        ? "原受理状态尚未核实，未重新提交任务" : null });
    });
  }

  cancel(executionRef: string): Promise<void> {
    return this.action(executionRef, async (epoch) => {
      // The original protocol caches only successful cancellation; not_found
      // is not cached. Same ref/action is one intended, idempotent effect.
      const result = await this.tool.taskCancel({ caller_idempotency_key: "component-recovery:cancel:" + executionRef,
        execution_ref: executionRef, reason: "用户通过任务恢复视图取消原任务。" });
      if (!this.current(epoch)) return;
      if (result.execution_ref !== executionRef) throw new RecoveryPageError("原取消回执引用不一致");
      this.publish({ ...this.snapshot, error: result.error?.message ?? null });
    });
  }

  acknowledge(): Promise<void> {
    const report = this.snapshot.report;
    if (report === null) return Promise.resolve();
    return this.action(report.execution_ref, async (epoch) => {
      const result = await this.tool.terminalReportAck({ caller_idempotency_key: "component-recovery:ack:" + report.report_ref,
        report_ref: report.report_ref, disposition: "accepted" });
      if (!this.current(epoch)) return;
      if (result.report_ref !== report.report_ref) throw new RecoveryPageError("原报告确认引用不一致");
      this.publish({ ...this.snapshot, error: result.acknowledged ? null : result.error?.message ?? "原报告确认尚未核实" });
    });
  }

  private action(executionRef: string, operation: (epoch: number) => Promise<void>): Promise<void> {
    if (this.closed || this.snapshot.busy || !this.snapshot.rows.some((row) => row.executionRef === executionRef)) {
      return Promise.resolve();
    }
    const epoch = ++this.epoch;
    this.publish({ ...this.snapshot, busy: true, selectedRef: executionRef, error: null,
      errorCode: null, errorTraceId: null, report: null });
    return operation(epoch).catch((error) => {
      if (this.current(epoch)) this.publish({ ...this.snapshot, ...failure(error) });
    }).finally(() => {
      if (this.current(epoch)) this.publish({ ...this.snapshot, busy: false });
    });
  }

  dispose(): void {
    if (this.closed) return;
    this.closed = true;
    this.listeners.clear();
    this.stop();
  }

  private current(epoch: number): boolean { return !this.closed && this.epoch === epoch; }
  private publish(snapshot: ComponentRecoverySnapshot): void {
    this.snapshot = snapshot;
    for (const listener of this.listeners) listener();
  }
}

function failure(error: unknown): Pick<ComponentRecoverySnapshot, "error" | "errorCode" | "errorTraceId"> {
  const code = error instanceof DesktopRuntimeError && /^[a-z][a-z0-9_.-]{0,159}$/.test(error.code) ? error.code : null;
  const trace = error instanceof DesktopRuntimeError && /^[a-f0-9]{32}$/.test(error.traceId) ? error.traceId : null;
  return { error: error instanceof RecoveryPageError ? error.message
    : runtimeErrorText(error, "任务来源暂时不可用，请稍后刷新"), errorCode: code, errorTraceId: trace };
}
