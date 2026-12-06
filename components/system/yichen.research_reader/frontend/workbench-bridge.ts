import type {
  ComponentLlmWorkbenchTool,
  ComponentWorkbenchTaskSubmitRequest,
  ComponentWorkbenchTaskSubmitResponse,
  ComponentWorkbenchTerminalReport,
} from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/llm-workbench.js";

/** Integration port, not a new model service. A native registered target owner must supply it. */
export interface ManagedReadingTaskOwner {
  loadPrepared(requestRef: string): Promise<{
    request: ComponentWorkbenchTaskSubmitRequest;
    executionRef: string | null;
    cancelled: boolean;
    cancelIdempotencyKey: string;
  }>;
  markSubmissionUncertain(requestRef: string): Promise<void>;
  bindSubmission(requestRef: string, response: ComponentWorkbenchTaskSubmitResponse): Promise<void>;
  revokePublicationIntent(requestRef: string): Promise<void>;
  /** Must atomically validate source/scope/seal/binding/intent/CAS and persist receipt before returning. */
  consumeTerminal(report: ComponentWorkbenchTerminalReport): Promise<
    { ackKey: string; disposition: "accepted"; reason?: never }
    | { ackKey: string; disposition: "dropped"; reason: string }
  >;
  markAcknowledged(reportRef: string): Promise<void>;
}

export class ReadingWorkbenchBridge {
  private readonly pending = new Map<string, Promise<string | null>>();
  private consuming: Promise<void> | null = null;

  constructor(
    private readonly workbench: ComponentLlmWorkbenchTool,
    private readonly owner: ManagedReadingTaskOwner,
  ) {}

  submit(requestRef: string): Promise<string | null> {
    const existing = this.pending.get(requestRef);
    if (existing) return existing;
    const operation = this.submitOnce(requestRef).finally(() => this.pending.delete(requestRef));
    this.pending.set(requestRef, operation);
    return operation;
  }

  private async submitOnce(requestRef: string): Promise<string | null> {
    const prepared = await this.owner.loadPrepared(requestRef);
    this.validateCancelKey(prepared.cancelIdempotencyKey);
    if (prepared.cancelled) throw new Error("reader.task.intent_revoked");
    if (prepared.executionRef) return prepared.executionRef;
    await this.owner.markSubmissionUncertain(requestRef);
    // A transport retry reuses this exact persisted request and idempotency key.
    const result = await this.workbench.taskSubmit(prepared.request);
    await this.owner.bindSubmission(requestRef, result);
    if (!result.admitted || !result.execution_ref) throw new Error("reader.task.not_admitted");
    // A cancellation during submit must also cancel the now-known execution.
    const bound = await this.owner.loadPrepared(requestRef);
    if (bound.cancelled) {
      await this.workbench.taskCancel({
        caller_idempotency_key: prepared.cancelIdempotencyKey,
        execution_ref: result.execution_ref, reason: "用户取消研读任务",
      });
      return null;
    }
    return result.execution_ref;
  }

  async cancel(requestRef: string): Promise<void> {
    await this.owner.revokePublicationIntent(requestRef);
    const prepared = await this.owner.loadPrepared(requestRef);
    this.validateCancelKey(prepared.cancelIdempotencyKey);
    if (!prepared.executionRef) return;
    await this.workbench.taskCancel({
      caller_idempotency_key: prepared.cancelIdempotencyKey,
      execution_ref: prepared.executionRef, reason: "用户取消研读任务",
    });
  }

  private validateCancelKey(value: string): void {
    if (!value.trim() || value !== value.trim() || value.length > 200) throw new Error("reader.task.invalid_cancel_key");
  }

  /** Called by the existing host task owner/readiness event, never a private polling loop. */
  consumePending(): Promise<void> {
    if (this.consuming) return this.consuming;
    this.consuming = this.consumeBatch().finally(() => { this.consuming = null; });
    return this.consuming;
  }

  private async consumeBatch(): Promise<void> {
    const delivery = await this.workbench.terminalReportPull({ limit: 20 });
    for (const report of delivery.reports) {
      // No parsing of result_summary into business data. Sealed target is authoritative.
      const receipt = await this.owner.consumeTerminal(report);
      const ack = await this.workbench.terminalReportAck({
        caller_idempotency_key: receipt.ackKey,
        report_ref: report.report_ref,
        disposition: receipt.disposition,
        ...(receipt.disposition === "dropped" ? { reason: receipt.reason } : {}),
      });
      if (!ack.acknowledged) throw new Error("reader.task.ack_failed");
      await this.owner.markAcknowledged(report.report_ref);
    }
  }
}
