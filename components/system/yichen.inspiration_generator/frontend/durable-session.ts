import type { InspirationDurableState, InspirationSessionPort } from "../../../../apps/yichen-desktop-ui/src/components/component-authoring-api.js";
import type { WorkbenchTaskPort, WorkbenchTaskRequest, WorkbenchTerminalReport } from "./host-ports.js";
import type { InspirationGeneratorController } from "./controller.js";
import type { ComponentSnapshot, SharedInspirationDraft } from "./model.js";

export type { SharedInspirationDraft } from "./model.js";
type Document = InspirationDurableState<SharedInspirationDraft, ComponentSnapshot>;
type Port = InspirationSessionPort<SharedInspirationDraft, ComponentSnapshot>;
type Claim = Awaited<ReturnType<Port["claim"]>>;

export class DurableInspirationSession {
  private ownership: Claim | null = null;
  private claimPending: Promise<Claim> | null = null;
  private releasePending: Promise<void> | null = null;
  private background: Promise<void> | null = null;
  private stopped = false;
  private projectionAdmission: (() => Promise<string>) | undefined;
  constructor(private readonly originalTask: WorkbenchTaskPort, private readonly port: Port) {}

  readonly workbench: WorkbenchTaskPort = {
    taskSubmit: async (request) => {
      const proof = await this.projectionAdmission?.();
      const response = await this.port.submit(this.current().claim, request, proof);
      await this.refresh();
      return response;
    },
    taskGet: (request) => this.originalTask.taskGet(request),
    taskCancel: (request) => this.originalTask.taskCancel(request),
    terminalReportPull: (request) => this.originalTask.terminalReportPull(request),
    terminalReportAck: async (request) => {
      const response = await this.originalTask.terminalReportAck(request);
      await this.refresh();
      return response;
    },
  };

  async initialize(): Promise<Document> {
    if (this.stopped) throw new Error("inspiration_execution_not_owned");
    if (this.ownership !== null) return this.ownership.document;
    const pending = this.claimPending ??= this.port.claim();
    try {
      const ownership = await pending;
      if (this.stopped) throw new Error("inspiration_execution_not_owned");
      this.ownership = ownership;
      return ownership.document;
    } finally {
      if (this.claimPending === pending) this.claimPending = null;
    }
  }

  release(): Promise<void> {
    if (this.releasePending !== null) return this.releasePending;
    this.stopped = true;
    const ownership = this.ownership;
    const pending = this.claimPending;
    this.ownership = null;
    // Keep the instance disposal pending until this exact claim is returned, even if its reply was late.
    this.releasePending = (async () => {
      const owned = ownership ?? await pending?.catch(() => null);
      if (owned) await this.port.release(owned.claim);
    })();
    return this.releasePending;
  }

  async refresh(): Promise<Document> {
    const current = this.current();
    const read = await this.port.read();
    if (this.ownership === current && read.revision >= current.document.revision) current.document = read;
    return current.document;
  }

  snapshot(): Document { return this.current().document; }

  projectUnconfirmed(controller: InspirationGeneratorController, state: Document): void {
    const record = state.last_unconfirmed;
    if (!record || !state.result || state.pending || state.last_ack?.confirmed === false) return;
    if (record.report_ref === null) {
      controller.markInterruptedAttempt(record.caller_key, record.reason === "worker_replaced");
    } else if (record.execution_ref !== null && (state.result.delivery_timing?.execution_ref === record.execution_ref ||
      state.result.active_execution_ref === record.execution_ref || state.result.session?.rounds.some((round) =>
        round.attempts.some((attempt) => attempt.execution_ref === record.execution_ref)))) {
      controller.markUnconfirmedAcknowledgement();
    }
  }

  setProjectionAdmission(admission: (() => Promise<string>) | undefined): void {
    this.projectionAdmission = admission;
  }

  readonly prepare = async (request: WorkbenchTaskRequest, result: ComponentSnapshot, expectedDraftRevision?: number): Promise<void> => {
    const current = this.current();
    const proof = await this.projectionAdmission?.();
    await this.commitMutation({ kind: "begin", expected_result_revision: current.document.result_revision,
      expected_draft_revision: expectedDraftRevision ?? current.document.draft_revision, caller_key: request.caller_idempotency_key, result }, proof);
  };

  readonly consume = async (report: WorkbenchTerminalReport, disposition: "accepted" | "dropped", reason: string | undefined, result: ComponentSnapshot): Promise<void> => {
    const current = this.current();
    await this.commitMutation({ kind: "consume", expected_result_revision: current.document.result_revision, execution_ref: report.execution_ref,
      report_ref: report.report_ref, disposition, reason: reason ?? null, result });
  };

  async saveDraft(expected: number, draft: SharedInspirationDraft, proof?: string): Promise<Document> {
    return this.commitMutation({ kind: "draft", expected_draft_revision: expected, draft }, proof);
  }

  async saveSettled(result: ComponentSnapshot): Promise<void> {
    const state = await this.refresh();
    // A rejected initial Begin must not replace the previous generation's result.
    if (result.session && result.session.generation_session_id !== state.result?.session?.generation_session_id) return;
    if (!state.pending && (!state.last_ack || state.last_ack.confirmed)) {
      if (JSON.stringify(state.result) !== JSON.stringify(result)) {
        await this.commitMutation({ kind: "save", expected_result_revision: state.result_revision, result });
      }
    }
  }

  async cancelOriginalTask(): Promise<void> {
    const pending = (await this.refresh()).pending;
    if (!pending) return;
    if (!pending.execution_ref) throw new Error("尚未确认工作台已接收这次生成任务。");
    const response = await this.originalTask.taskCancel({ execution_ref: pending.execution_ref,
      caller_idempotency_key: `cancel:${pending.execution_ref.slice(5, 37)}`,
      reason: "灵感组件已结束或清空本次生成，不再接收该任务结果。" });
    if (response.error && response.disposition !== "not_found") throw response.error;
  }

  settleLocalOperation(controller: InspirationGeneratorController, wait: (ms: number) => Promise<void>): Promise<void> {
    if (this.background !== null) return this.background;
    const job = this.reconcile(controller, wait);
    this.background = job;
    void job.then(() => { this.background = null; }, () => { this.background = null; });
    return job;
  }

  private async reconcile(controller: InspirationGeneratorController, wait: (ms: number) => Promise<void>): Promise<void> {
    let unavailableChecks = 0;
    // Only the original key/ref can be observed; an unknown receipt is never retried as a submit.
    for (let step = 0; !this.stopped; step += 1) {
      let state = await this.refresh();
      const pendingBefore = state.pending;
      const ackBefore = state.last_ack;
      if (pendingBefore?.started && !pendingBefore.rejected || ackBefore?.confirmed === false) {
        const current = this.current();
        state = this.observe(await this.port.recover(current.claim));
        if (!state.pending && state.last_ack?.confirmed !== false && state.result &&
          state.last_unconfirmed && (state.last_unconfirmed.caller_key === pendingBefore?.caller_key ||
            state.last_unconfirmed.report_ref !== null && state.last_unconfirmed.report_ref === ackBefore?.report_ref)) {
          controller.restore(state.result);
          this.projectUnconfirmed(controller, state);
          return;
        }
      }
      if (state.last_ack && !state.last_ack.confirmed) {
        const ack = state.last_ack;
        const response = await this.workbench.terminalReportAck({
          report_ref: ack.report_ref, caller_idempotency_key: ack.caller_key, disposition: ack.disposition,
          ...(ack.reason === null ? {} : { reason: ack.reason }),
        });
        if (!response.acknowledged) throw new Error("inspiration_ack_unconfirmed");
        return;
      }
      if (state.pending === null) return;
      if (state.pending.started && !state.pending.rejected && state.pending.execution_ref === null) {
        state = this.observe(await this.port.admission(state.pending.caller_key));
      }
      const pending = state.pending;
      if (!pending || !state.result) return;
      if (!pending.started || pending.rejected) {
        controller.restore(state.result);
        controller.endRecoveredAttempt(pending.caller_key);
        await this.commitMutation({ kind: "failed", expected_result_revision: state.result_revision,
          caller_key: pending.caller_key, result: controller.getSnapshot() });
        return;
      }
      if (pending.execution_ref !== null) {
        const current = await this.originalTask.taskGet({ execution_ref: pending.execution_ref });
        if (current.task?.lifecycle_state === "terminal") {
          const pulled = await this.originalTask.terminalReportPull({ execution_ref: pending.execution_ref, limit: 1 });
          const report = pulled.reports.find((item) => item.execution_ref === pending.execution_ref);
          if (report) {
            controller.restore(state.result);
            await controller.commitRecoveredReport(pending.caller_key, report);
            continue;
          }
        } else if (current.task) {
          unavailableChecks = 0;
          await wait(step < 4 ? 1_500 : 10_000);
          continue;
        }
      }
      if (++unavailableChecks >= 8) {
        throw new Error("inspiration_submit_outcome_unknown");
      }
      await wait(step < 4 ? 1_500 : 10_000);
    }
  }

  private observe(state: Document): Document {
    const current = this.current();
    if (state.revision >= current.document.revision) current.document = state;
    return current.document;
  }

  private current() {
    if (!this.ownership || this.stopped) throw new Error("inspiration_execution_not_owned");
    return this.ownership;
  }

  private async commitMutation(mutation: Parameters<Port["mutate"]>[1], proof?: string): Promise<Document> {
    const current = this.current();
    const state = await this.port.mutate(current.claim, mutation, proof);
    if (this.ownership === current && state.revision >= current.document.revision) current.document = state;
    // Keep the exact mutation receipt distinct from a newer observed document.
    return state;
  }
}
