import assert from "node:assert/strict";
import test from "node:test";

import { InspirationGeneratorController } from "../../../components/system/yichen.inspiration_generator/frontend/controller.js";
import { DurableInspirationSession, type SharedInspirationDraft } from "../../../components/system/yichen.inspiration_generator/frontend/durable-session.js";
import type {
  WorkbenchTaskPort,
  WorkbenchTaskRequest,
  WorkbenchTerminalReport,
} from "../../../components/system/yichen.inspiration_generator/frontend/host-ports.js";
import {
  cloneTemplate,
  type ComponentSnapshot,
  type IdFactory,
  type TemplateDefinition,
} from "../../../components/system/yichen.inspiration_generator/frontend/model.js";
import type { ComponentWorkbenchAssetBinding } from "../src/components/component-standard-tools/llm-workbench.js";
import type { InspirationSessionPort } from "../src/components/component-authoring-api.js";

const template: TemplateDefinition = {
  schema_version: "1",
  template_id: "test.template",
  template_revision: 1,
  name: "测试模板",
  task_instruction: "生成一条测试创意。",
  row_axis: {
    axis_id: "topic",
    label: "主题",
    entries: [
      {
        row_entry_id: "row_1",
        label: "第一行",
        description: "测试行",
        order: 0,
      },
    ],
  },
  fields: [
    {
      field_id: "idea",
      label: "创意",
      explanation: { parts: [{ kind: "text", text: "简短内容" }] },
      required: true,
      max_length: 80,
      order: 0,
    },
  ],
  combination_pattern: "{创意}",
  built_in: false,
};

class SequenceIds implements IdFactory {
  private value = 0;
  next(prefix: string): string {
    this.value += 1;
    return `${prefix}_${this.value}`;
  }
}

function deferred() {
  let resolve!: () => void;
  const promise = new Promise<void>((resolvePromise) => {
    resolve = resolvePromise;
  });
  return { promise, resolve };
}

async function waitFor(predicate: () => boolean): Promise<void> {
  for (let pass = 0; pass < 100; pass += 1) {
    if (predicate()) return;
    await Promise.resolve();
  }
  throw new Error("condition did not become true");
}

type PromptData = {
  generation_session_id: string;
  round_id: string;
  round_index: number;
  row_axis: { entries: Array<{ row_entry_id: string }> };
  response_schema: { properties: Record<string, unknown> };
};

function promptData(request: WorkbenchTaskRequest): PromptData {
  return request.context?.task_input as unknown as PromptData;
}

function resultFor(request: WorkbenchTaskRequest, idea?: string): string {
  const data = promptData(request);
  const candidate = data.response_schema.properties.candidate_revision as
    | { enum?: number[] }
    | undefined;
  if (candidate) {
    return JSON.stringify({
      schema_version: "1",
      generation_session_id: data.generation_session_id,
      round_id: data.round_id,
      row_entry_id: data.row_axis.entries[0]?.row_entry_id,
      candidate_revision: candidate.enum?.[0],
      values: { idea: idea ?? "重生创意" },
    });
  }
  return JSON.stringify({
    schema_version: "1",
    generation_session_id: data.generation_session_id,
    round_id: data.round_id,
    round_index: data.round_index,
    rows: [{ row_entry_id: "row_1", values: { idea: idea ?? "测试创意" } }],
  });
}

function summary(
  executionRef: string,
  terminal = false,
  disposition: "completed" | "cancelled" = "completed",
) {
  return {
    execution_ref: executionRef,
    task_port_ref: "port:component",
    lifecycle_state: terminal ? ("terminal" as const) : ("active" as const),
    phase: terminal ? null : ("executing" as const),
    terminal_disposition: terminal ? disposition : null,
    display: {
      display_locale: "zh-CN",
      display_name: "智能体",
      display_title: "灵感生成",
    },
    created_at_unix_ms: 1,
    updated_at_unix_ms: 2,
    finalized_at_unix_ms: terminal ? 2 : null,
    artifacts: [],
    artifact_count: 0,
    artifacts_truncated: false,
    provenance: [],
    provenance_count: 0,
    provenance_truncated: false,
    errors: [],
    error_count: 0,
    errors_truncated: false,
  };
}

function report(
  executionRef: string,
  request: WorkbenchTaskRequest,
  disposition: "completed" | "cancelled" = "completed",
  resultSummary = resultFor(request),
): WorkbenchTerminalReport {
  return {
    schema_version: "terminal-report.v1",
    report_ref: `terminal-report:${executionRef.slice(-64)}`,
    execution_ref: executionRef,
    external_task_ref: request.external_task_ref ?? null,
    task_port_ref: "port:component",
    result_summary: resultSummary,
    terminal_disposition: disposition,
    finalized_at_unix_ms: 2,
    acceptance_coverage_verified: disposition === "completed",
    required_evidence_committed: disposition === "completed",
    structured_self_review_committed: disposition === "completed",
    artifacts: [],
    artifact_count: 0,
    artifacts_truncated: false,
    errors: [],
    error_count: 0,
    errors_truncated: false,
    final_record_sha256: "a".repeat(64),
    report_sha256: "b".repeat(64),
  };
}

class MockWorkbench implements WorkbenchTaskPort {
  readonly submissions: WorkbenchTaskRequest[] = [];
  readonly byExecution = new Map<string, WorkbenchTaskRequest>();
  readonly cancelled: string[] = [];
  readonly cancellationAttempts: string[] = [];
  readonly getCalls: string[] = [];
  readonly pullCalls: string[] = [];
  readonly resultTexts: string[] = [];
  readonly resultOverrides = new Map<string, string>();
  readonly acknowledgements: Array<{
    report_ref: string;
    disposition: string;
  }> = [];
  runningPolls = 0;
  readonly submitGates: Array<ReturnType<typeof deferred>> = [];
  readonly getGates: Array<ReturnType<typeof deferred>> = [];
  readonly pullGates: Array<ReturnType<typeof deferred>> = [];
  cancelGate: ReturnType<typeof deferred> | null = null;
  completeAfterCancel = false;
  keepActive = false;
  cancellationFailuresRemaining = 0;
  getFailuresRemaining = 0;
  pullFailuresRemaining = 0;
  ackFailuresRemaining = 0;
  ackRetryable = true;
  readonly acknowledgementKeys: string[] = [];
  readonly cancellationKeys: string[] = [];

  constructor(private readonly invalidOutputFor?: (request: WorkbenchTaskRequest) => boolean) {}

  async taskSubmit(request: WorkbenchTaskRequest) {
    this.submissions.push(request);
    const executionRef = `task:${this.submissions.length.toString(16).padStart(64, "0")}`;
    this.byExecution.set(executionRef, request);
    const resultText = this.resultTexts[this.submissions.length - 1];
    if (resultText !== undefined)
      this.resultOverrides.set(executionRef, resultText);
    const gate = this.submitGates.shift();
    if (gate) await gate.promise;
    return {
      schema_version: "2.0" as const,
      operation: "llm.task.submit.result" as const,
      caller_idempotency_key: request.caller_idempotency_key,
      task_port_ref: "port:component",
      disposition: "admitted" as const,
      admitted: true,
      retryable: false,
      retry_after_unix_ms: null,
      execution_ref: executionRef,
      lifecycle_state: "queued" as const,
      display: {
        display_locale: "zh-CN",
        display_name: "智能体",
        display_title: "灵感生成",
      },
      error: null,
    };
  }

  async taskGet({ execution_ref }: { execution_ref: string }) {
    this.getCalls.push(execution_ref);
    if (this.getFailuresRemaining > 0) {
      this.getFailuresRemaining -= 1;
      throw { code: "llm.transport_unavailable", retryable: true };
    }
    const gate = this.getGates.shift();
    if (gate) await gate.promise;
    const request = this.byExecution.get(execution_ref);
    if (!request) {
      return {
        schema_version: "2.0" as const,
        operation: "llm.task.get.result" as const,
        execution_ref,
        disposition: "not_found" as const,
        task: null,
        error: {
          code: "task_not_found",
          message: "not found",
          retryable: false,
        },
      };
    }
    if (this.cancelled.includes(execution_ref) && !this.completeAfterCancel) {
      return {
        schema_version: "2.0" as const,
        operation: "llm.task.get.result" as const,
        execution_ref,
        disposition: "final" as const,
        task: summary(execution_ref, true, "cancelled"),
        error: null,
      };
    }
    if (this.keepActive) {
      return {
        schema_version: "2.0" as const,
        operation: "llm.task.get.result" as const,
        execution_ref,
        disposition: "active" as const,
        task: summary(execution_ref),
        error: null,
      };
    }
    if (this.runningPolls > 0) {
      this.runningPolls -= 1;
      return {
        schema_version: "2.0" as const,
        operation: "llm.task.get.result" as const,
        execution_ref,
        disposition: "active" as const,
        task: summary(execution_ref),
        error: null,
      };
    }
    return {
      schema_version: "2.0" as const,
      operation: "llm.task.get.result" as const,
      execution_ref,
      disposition: "final" as const,
      task: summary(execution_ref, true),
      error: null,
    };
  }

  async taskList() {
    return {
      schema_version: "2.0" as const,
      operation: "llm.task.list.result" as const,
      tasks: [],
      next_cursor: null,
    };
  }

  async taskCancel(input: {
    caller_idempotency_key: string;
    execution_ref: string;
    reason: string;
  }) {
    this.cancellationAttempts.push(input.execution_ref);
    this.cancellationKeys.push(input.caller_idempotency_key);
    if (this.cancelGate) await this.cancelGate.promise;
    if (this.cancellationFailuresRemaining > 0) {
      this.cancellationFailuresRemaining -= 1;
      throw new Error("workbench cancellation unavailable");
    }
    this.cancelled.push(input.execution_ref);
    return {
      schema_version: "2.0" as const,
      operation: "llm.task.cancel.result" as const,
      caller_idempotency_key: input.caller_idempotency_key,
      execution_ref: input.execution_ref,
      disposition: "cancelling" as const,
      lifecycle_state: "cancelling" as const,
      error: null,
    };
  }

  async terminalReportPull(input: { execution_ref?: string } = {}) {
    const gate = this.pullGates.shift();
    this.pullCalls.push(input.execution_ref ?? "*");
    if (this.pullFailuresRemaining > 0) {
      this.pullFailuresRemaining -= 1;
      return {
        schema_version: "2.0" as const,
        operation: "llm.task.terminal-report.pull.result" as const,
        reports: [],
      };
    }
    if (gate) await gate.promise;
    const reports = [...this.byExecution.entries()]
      .filter(
        ([executionRef]) =>
          input.execution_ref === undefined ||
          input.execution_ref === executionRef,
      )
      .map(([executionRef, request]) =>
        report(
          executionRef,
          request,
          this.cancelled.includes(executionRef) && !this.completeAfterCancel
            ? "cancelled"
            : "completed",
          this.invalidOutputFor?.(request)
            ? "{}"
            : resultFor(request, this.resultOverrides.get(executionRef)),
        ),
      );
    return {
      schema_version: "2.0" as const,
      operation: "llm.task.terminal-report.pull.result" as const,
      reports,
    };
  }

  async terminalReportAck(input: {
    caller_idempotency_key: string;
    report_ref: string;
    disposition: "accepted" | "dropped";
    reason?: string | null;
  }) {
    this.acknowledgements.push(input);
    this.acknowledgementKeys.push(input.caller_idempotency_key);
    const failed = this.ackFailuresRemaining > 0;
    if (failed) this.ackFailuresRemaining -= 1;
    return {
      schema_version: "2.0" as const,
      operation: "llm.task.terminal-report.ack.result" as const,
      caller_idempotency_key: input.caller_idempotency_key,
      report_ref: input.report_ref,
      disposition: input.disposition,
      acknowledged: !failed,
      acknowledged_at_unix_ms: failed ? null : 3,
      error: failed
        ? {
            code: "llm.ack_unavailable",
            message: "unavailable",
            retryable: this.ackRetryable,
          }
        : null,
    };
  }
}

function controller(
  workbench: MockWorkbench,
  source = template,
  onDeliveryWarning?: (message: string) => void,
) {
  const requestIds = new SequenceIds();
  return new InspirationGeneratorController({
    template: source,
    workbench,
    createRequestId: () => requestIds.next("request"),
    idFactory: new SequenceIds(),
    pollDelayMs: 0,
    ...(onDeliveryWarning ? { onDeliveryWarning } : {}),
  });
}

test("durable Get and Pull uncertainty keep the original task and save an aligned blank result", async () => {
  type Port = InspirationSessionPort<SharedInspirationDraft, ComponentSnapshot>;
  for (const scenario of ["get", "pull", "explicit-stop"] as const) {
    const workbench = new MockWorkbench();
    workbench.resultTexts.push("");
    if (scenario === "pull") workbench.pullFailuresRemaining = 3;
    else workbench.getFailuresRemaining = 3;
    let state: Awaited<ReturnType<Port["read"]>> = { revision: 0, result_revision: 0, draft_revision: 0,
      pending: null, result: null, last_ack: null, draft: null, last_unconfirmed: null };
    const read = async () => {
      if (state.last_ack && !state.last_ack.confirmed && workbench.acknowledgements.some((ack) => ack.report_ref === state.last_ack?.report_ref)) {
        state = { ...state, revision: state.revision + 1, last_ack: { ...state.last_ack, confirmed: true } };
      }
      return state;
    };
    const unexpected = async (): Promise<never> => { throw new Error("unexpected owner operation"); };
    const port: Port = {
      read, recover: read,
      async claim() { return { claim: "claim", document: state }; },
      async mutate(claim, request) {
        assert.equal(claim, "claim");
        if (request.kind === "begin") {
          assert.equal(state.pending, null);
          state = { ...state, revision: 1, result_revision: 1, result: request.result,
            pending: { caller_key: request.caller_key, execution_ref: null, started: false, rejected: false } };
        } else {
          assert.equal(request.kind, "consume");
          assert.equal(request.execution_ref, state.pending?.execution_ref);
          assert.equal(workbench.acknowledgements.length, 0);
          state = { ...state, revision: 3, result_revision: 2, result: JSON.parse(JSON.stringify(request.result)), pending: null,
            last_ack: { report_ref: request.report_ref, caller_key: `ack:${request.report_ref.slice(-64)}`,
              disposition: request.disposition, reason: request.reason, confirmed: false } };
        }
        return state;
      },
      async submit(claim, request) {
        assert.equal(claim, "claim");
        assert.ok(state.pending && state.pending.caller_key === request.caller_idempotency_key);
        const response = await workbench.taskSubmit(request);
        state = { ...state, revision: 2, pending: { ...state.pending, started: true, execution_ref: response.execution_ref } };
        return response;
      },
      release: unexpected, admission: unexpected,
    };
    const durable = new DurableInspirationSession(workbench, port);
    await durable.initialize();
    const subject = new InspirationGeneratorController({ template, workbench: durable.workbench,
      createRequestId: () => "original-request", idFactory: new SequenceIds(), pollDelayMs: 0,
      durable: { beforeSubmit: durable.prepare, beforeAck: durable.consume, cancelOriginal: () => durable.cancelOriginalTask() },
    });

    await subject.generate(2);
    const execution = state.pending?.execution_ref;
    assert.ok(execution);
    assert.equal(workbench.submissions.length, 1);
    assert.deepEqual(workbench.cancellationAttempts, []);
    const unresolved = subject.getSnapshot();
    assert.equal(unresolved.session?.phase, "generating");
    assert.equal(unresolved.session?.rounds.at(0)?.attempts.at(0)?.status, "pending");
    assert.equal(unresolved.active_execution_ref, null);
    assert.match(unresolved.session?.last_error ?? "", /尚未确认/u);
    assert.deepEqual(workbench.acknowledgements, []);
    if (scenario === "explicit-stop") await subject.stop();
    await durable.settleLocalOperation(subject, unexpected);
    assert.equal(workbench.submissions.length, 1);
    assert.deepEqual(workbench.cancellationAttempts, scenario === "explicit-stop" ? [execution] : []);
    assert.equal(state.pending, null);
    assert.equal(durable.snapshot().last_ack?.confirmed, true);
    assert.equal(subject.getSnapshot().session?.rounds.at(0)?.attempts.at(0)?.status,
      scenario === "explicit-stop" ? "cancelled" : "succeeded");
    if (scenario !== "explicit-stop") {
      const { result, last_ack } = await port.read();
      assert.ok(result);
      assert.equal(last_ack?.disposition, "accepted");
      const reopened = controller(workbench);
      reopened.restore(result);
      assert.deepEqual(reopened.getValidRows().map(({ row_entry_id, values, combined_text }) =>
        ({ row_entry_id, values, combined_text })), [{ row_entry_id: "row_1", values: { idea: "" }, combined_text: "" }]);
      assert.equal(workbench.submissions.length, 1);
    }
  }
});

test("submits one complete V2 task and ACKs only after accepting the table", async () => {
  const workbench = new MockWorkbench();
  const subject = controller(workbench);
  await subject.generate(1);

  assert.equal(workbench.submissions.length, 1);
  const request = workbench.submissions[0];
  assert.ok(request);
  assert.equal("channel_id" in request, false);
  assert.equal("model_id" in request, false);
  assert.equal("messages" in (request.context ?? {}), false);
  assert.match(request.goal, /灵感表/u);
  assert.equal(subject.getSnapshot().session?.phase, "completed");
  assert.equal(subject.getSnapshot().session?.rounds[0]?.attempts.length, 1);
  assert.equal(subject.getSnapshot().active_execution_ref, null);
  assert.deepEqual(
    workbench.acknowledgements.map((item) => item.disposition),
    ["accepted"],
  );
});

test("the owner stores accepted rows before ACK and a failed store does not consume the report", async () => {
  const workbench = new MockWorkbench();
  const order: string[] = [];
  const requestIds = new SequenceIds();
  const allowCommit = deferred();
  const subject = new InspirationGeneratorController({
    template,
    workbench,
    createRequestId: () => requestIds.next("request"),
    idFactory: requestIds,
    pollDelayMs: 0,
    durable: {
      async beforeSubmit(request, snapshot) {
        assert.equal(workbench.submissions.length, 0);
        assert.equal(snapshot.session?.rounds[0]?.attempts[0]?.external_task_ref, request.caller_idempotency_key);
        order.push("claim");
      },
      async beforeAck(report, disposition, _reason, snapshot) {
        assert.equal(workbench.submissions.length, 1);
        assert.equal(workbench.acknowledgements.length, 0);
        assert.equal(disposition, "accepted");
        assert.equal(snapshot.session?.rounds[0]?.status, "accepted");
        assert.equal(snapshot.session?.rounds[0]?.attempts[0]?.execution_ref, report.execution_ref);
        order.push("compare-and-save");
        await allowCommit.promise;
        throw new Error("fixture write did not commit");
      },
    },
  });
  const work = subject.generate(1);
  await waitFor(() => order.includes("compare-and-save"));
  assert.notEqual(subject.getSnapshot().session?.rounds[0]?.status, "accepted");
  assert.equal(subject.getSnapshot().session?.rounds[0]?.rows.length, 0);
  assert.equal(subject.getSnapshot().delivery_timing?.result_state_committed_at, null);
  allowCommit.resolve();
  await work;
  assert.deepEqual(order, ["claim", "compare-and-save"]);
  assert.equal(workbench.submissions.length, 1);
  assert.deepEqual(workbench.acknowledgements, []);
});

test("does not create an external repair loop for invalid structured output", async () => {
  const workbench = new MockWorkbench(() => true);
  const subject = controller(workbench);
  await subject.generate(1);

  const snapshot = subject.getSnapshot();
  assert.equal(workbench.submissions.length, 1);
  assert.equal(snapshot.session?.phase, "completed_with_failures");
  assert.equal(snapshot.session?.rounds[0]?.status, "validation_failed");
  assert.deepEqual(snapshot.session?.rounds[0]?.rows, []);
  assert.deepEqual(subject.getValidRows(), []);
  assert.ok(snapshot.session?.last_error);
  const [executionRef] = [...workbench.byExecution.keys()];
  assert.ok(executionRef);
  assert.deepEqual(workbench.getCalls, [executionRef]);
  assert.deepEqual(workbench.pullCalls, [executionRef]);
  assert.deepEqual(
    workbench.acknowledgements.map(({ disposition, report_ref }) => ({ disposition, report_ref })),
    [{ disposition: "dropped", report_ref: `terminal-report:${executionRef.slice(-64)}` }],
  );
  assert.equal(snapshot.delivery_timing?.validation_outcome, "invalid");
  assert.equal(snapshot.delivery_timing?.result_state_committed_at, null);
  assert.equal(snapshot.delivery_timing?.result_state_emitted_at, null);
  assert.equal(snapshot.delivery_timing?.ack_committed, true);
});

test("transient task reads and delayed report publication reuse the admitted task", async () => {
  const workbench = new MockWorkbench();
  workbench.getFailuresRemaining = 1;
  workbench.pullFailuresRemaining = 1;
  const subject = controller(workbench);
  await subject.generate(1);
  assert.equal(workbench.submissions.length, 1);
  assert.equal(workbench.getCalls.length, 2);
  assert.equal(workbench.pullCalls.length, 2);
  const snapshot = subject.getSnapshot();
  assert.equal(snapshot.session?.phase, "completed");
  assert.equal(snapshot.delivery_timing?.execution_ref, workbench.getCalls[0]);
  assert.ok(snapshot.delivery_timing?.terminal_first_observed_at);
  assert.equal(snapshot.delivery_timing?.poll_count, 2);
  assert.ok(snapshot.delivery_timing?.pull_started_at);
  assert.ok(snapshot.delivery_timing?.pull_completed_at);
  assert.equal(snapshot.delivery_timing?.pull_retry_count, 1);
  assert.equal(snapshot.delivery_timing?.validation_outcome, "valid");
  assert.ok(snapshot.delivery_timing?.result_state_committed_at);
  assert.ok(snapshot.delivery_timing?.result_state_emitted_at);
  assert.ok(snapshot.delivery_timing?.ack_started_at);
  assert.ok(snapshot.delivery_timing?.ack_completed_at);
  assert.equal(snapshot.delivery_timing?.ack_retry_count, 0);
  assert.equal(snapshot.delivery_timing?.ack_committed, true);
  assert.equal(
    JSON.stringify(snapshot.delivery_timing).includes("测试创意"),
    false,
  );
});

test("ACK retries the exact receipt without regenerating accepted content", async () => {
  const workbench = new MockWorkbench();
  workbench.ackFailuresRemaining = 1;
  const warnings: string[] = [];
  const subject = controller(workbench, template, (message) =>
    warnings.push(message),
  );
  await subject.generate(1);
  assert.equal(workbench.submissions.length, 1);
  assert.equal(workbench.acknowledgements.length, 2);
  assert.equal(new Set(workbench.acknowledgementKeys).size, 1);
  assert.equal(subject.getSnapshot().session?.phase, "completed");
  assert.equal(subject.getSnapshot().delivery_timing?.ack_retry_count, 1);
  assert.equal(subject.getSnapshot().delivery_timing?.ack_committed, true);
  assert.deepEqual(warnings, []);
});

test("exhausted or non-retryable ACK warns honestly and does not block a fresh queue", async () => {
  for (const retryable of [true, false]) {
    const workbench = new MockWorkbench();
    workbench.ackFailuresRemaining = 10;
    workbench.ackRetryable = retryable;
    const warnings: string[] = [];
    const subject = controller(workbench, template, (message) =>
      warnings.push(message),
    );
    await subject.generate(1);
    assert.equal(workbench.acknowledgements.length, retryable ? 3 : 1);
    assert.equal(warnings.length, 1);
    assert.match(warnings[0] ?? "", /llm\.ack_unavailable/u);
    assert.equal(subject.isBusy(), false);
    subject.reset();
    assert.equal(subject.getSnapshot().session, null);
    workbench.ackFailuresRemaining = 0;
    await subject.generate(1);
    assert.equal(subject.getSnapshot().session?.phase, "completed");
  }
});

test("unconfirmed polling preserves the original task without cancellation or resubmission", async () => {
  const workbench = new MockWorkbench();
  workbench.getFailuresRemaining = 10;
  const subject = controller(workbench);
  await subject.generate(1);
  assert.equal(workbench.submissions.length, 1);
  const [executionRef] = [...workbench.byExecution.keys()];
  assert.ok(executionRef);
  assert.deepEqual(workbench.getCalls, [executionRef, executionRef, executionRef]);
  const snapshot = subject.getSnapshot();
  assert.match(
    snapshot.session?.last_error ?? "",
    /llm\.transport_unavailable/u,
  );
  assert.equal(snapshot.session?.rounds[0]?.status, "failed");
  assert.equal(snapshot.session?.rounds[0]?.attempts[0]?.execution_ref, executionRef);
  assert.deepEqual(subject.getValidRows(), []);
  assert.deepEqual(workbench.acknowledgements, []);
  assert.deepEqual(workbench.cancellationAttempts, []);
  assert.equal(subject.isBusy(), false);
});

test("cancellation retries are bounded and never hold the reset generation", async () => {
  for (const failures of [1, 10]) {
    const workbench = new MockWorkbench();
    workbench.cancellationFailuresRemaining = failures;
    const gate = deferred();
    workbench.getGates.push(gate);
    const warnings: string[] = [];
    const subject = controller(workbench, template, (message) =>
      warnings.push(message),
    );
    const generation = subject.generate(1);
    await waitFor(() => workbench.getCalls.length === 1);
    await subject.stop();
    assert.equal(subject.isBusy(), false);
    assert.equal(subject.getSnapshot().session, null);
    await waitFor(
      () => workbench.cancelled.length === 1 || warnings.length === 1,
    );
    assert.equal(workbench.cancellationAttempts.length, failures === 1 ? 2 : 3);
    assert.equal(new Set(workbench.cancellationKeys).size, 1);
    assert.equal(warnings.length, failures === 1 ? 0 : 1);
    gate.resolve();
    await generation;
  }
});

test("a later damaged table stops the sequence without discarding an accepted round", async () => {
  const workbench = new MockWorkbench((request) => promptData(request).round_index === 2);
  const subject = controller(workbench);
  await subject.generate(3);

  const failed = subject.getSnapshot().session;
  assert.ok(failed);
  assert.equal(failed.phase, "completed_with_failures");
  assert.deepEqual(failed.rounds.map(({ status }) => status), ["accepted", "validation_failed"]);
  assert.deepEqual(failed.rounds[1]?.rows, []);
  assert.deepEqual(subject.getValidRows().map(({ combined_text }) => combined_text), ["测试创意"]);
  assert.ok(failed.last_error);
  assert.equal(workbench.submissions.length, 2);
  assert.deepEqual(workbench.acknowledgements.map(({ disposition }) => disposition), ["accepted", "dropped"]);

  await subject.generate(1);
  const retried = subject.getSnapshot().session;
  assert.ok(retried);
  assert.equal(retried.phase, "completed");
  assert.notEqual(retried.generation_session_id, failed.generation_session_id);
  assert.equal(workbench.submissions.length, 3);
  assert.equal(retried.rounds.length, 1);
  assert.equal(retried.last_error, undefined);
  assert.equal(retried.rounds[0]?.rows[0]?.combined_text, "测试创意");
});

test("only user rejection replaces a valid blank row and preserves both candidates", async () => {
  const workbench = new MockWorkbench();
  const text = `  ${"new text ".repeat(10)}\r\nnext\tline  `;
  workbench.resultTexts.push("", text);
  const subject = controller(workbench);
  await subject.generate(1);
  const round = subject.getSnapshot().session?.rounds[0];
  assert.ok(round);
  const original = round.rows[0];
  assert.equal(workbench.submissions.length, 1);
  assert.ok(original);
  assert.equal(original.status, "valid");
  assert.equal(original.combined_text, "");

  await subject.rejectAndRegenerateRow(round.round_id, "row_1", "换一个方向");

  assert.equal(workbench.submissions.length, 2);
  assert.notEqual(
    workbench.submissions[0]?.external_task_ref,
    workbench.submissions[1]?.external_task_ref,
  );
  const replacement = subject.getValidRows()[0];
  assert.ok(replacement);
  assert.equal(replacement.row_entry_id, "row_1");
  assert.equal(replacement.candidate_revision, original.candidate_revision + 1);
  assert.deepEqual(replacement.values, { idea: text });
  assert.equal(replacement.combined_text, text);
  assert.deepEqual(replacement.rejected_history, [{
    candidate_revision: original.candidate_revision,
    values: { idea: "" },
    combined_text: "",
    reason: "换一个方向",
  }]);
  assert.deepEqual(workbench.acknowledgements.map(({ disposition }) => disposition), ["accepted", "accepted"]);
});

test("single-row regeneration drops its report if the target identity is no longer present", async () => {
  const workbench = new MockWorkbench();
  const requestIds = new SequenceIds();
  const commits: Array<{ disposition: string; rowIds: string[] }> = [];
  const subject = new InspirationGeneratorController({
    template,
    workbench,
    createRequestId: () => requestIds.next("request"),
    idFactory: requestIds,
    pollDelayMs: 0,
    durable: {
      async beforeSubmit() {},
      async beforeAck(_report, disposition, _reason, snapshot) {
        commits.push({
          disposition,
          rowIds: snapshot.session?.rounds.at(0)?.rows.map((row) => row.row_entry_id) ?? [],
        });
      },
    },
  });
  await subject.generate(1);
  const combined = subject.combine().at(0);
  const target = combined?.rows.at(0);
  assert.ok(combined && target);

  const reportGate = deferred();
  workbench.pullGates.push(reportGate);
  const regeneration = subject.rejectAndRegenerateRow(combined.round.round_id, target.row_entry_id);
  await waitFor(() => workbench.pullCalls.length === 2);
  // Simulate identity drift on the same retained row while its report arrives.
  target.row_entry_id = "other-row";
  reportGate.resolve();
  await regeneration;

  assert.deepEqual(commits, [
    { disposition: "accepted", rowIds: ["row_1"] },
    { disposition: "dropped", rowIds: ["other-row"] },
  ]);
  assert.deepEqual(workbench.acknowledgements.map(({ disposition }) => disposition), ["accepted", "dropped"]);
  assert.equal(subject.getSnapshot().delivery_timing?.result_state_committed_at, null);
});

test("separate rounds are separate complete tasks without message history", async () => {
  const workbench = new MockWorkbench();
  const subject = controller(workbench);
  await subject.generate(2);

  assert.equal(workbench.submissions.length, 2);
  const first = workbench.submissions[0];
  const second = workbench.submissions[1];
  assert.ok(first && second);
  assert.notEqual(promptData(first).round_id, promptData(second).round_id);
  assert.equal(
    workbench.submissions.some(
      (request) => "messages" in (request.context ?? {}),
    ),
    false,
  );
});

test("stop immediately clears the session without waiting for cancellation", async () => {
  const workbench = new MockWorkbench();
  const getGate = deferred();
  workbench.getGates.push(getGate);
  const cancelGate = deferred();
  workbench.cancelGate = cancelGate;
  const subject = controller(workbench);
  const generation = subject.generate(1);
  await waitFor(() => subject.getSnapshot().active_execution_ref !== null);
  const executionRef = subject.getSnapshot().active_execution_ref;
  const stopping = subject.stop();

  assert.equal(subject.getSnapshot().session, null);
  assert.equal(subject.getSnapshot().active_execution_ref, null);
  await stopping;
  assert.deepEqual(workbench.cancellationAttempts, [executionRef]);
  assert.deepEqual(workbench.acknowledgements, []);

  cancelGate.resolve();
  getGate.resolve();
  await generation;
  assert.deepEqual(workbench.cancelled, [executionRef]);
});

test("a late admission is cancelled and cannot write into a new generation epoch", async () => {
  const workbench = new MockWorkbench();
  const admissionGate = deferred();
  workbench.submitGates.push(admissionGate);
  const subject = controller(workbench);
  const staleGeneration = subject.generate(1);
  await waitFor(() => workbench.submissions.length === 1);
  const staleExecutionRef = `task:${"1".padStart(64, "0")}`;
  await subject.stop();
  assert.equal(subject.getSnapshot().session, null);
  assert.equal(subject.getSnapshot().active_execution_ref, null);

  admissionGate.resolve();
  await waitFor(() => workbench.cancelled.includes(staleExecutionRef));
  const freshGeneration = subject.generate(1);
  await freshGeneration;
  await staleGeneration;

  const snapshot = subject.getSnapshot();
  assert.equal(snapshot.session?.phase, "completed");
  assert.equal(snapshot.session?.rounds.length, 1);
  assert.deepEqual(
    workbench.acknowledgements.map((item) => item.disposition),
    ["accepted"],
  );
  assert.deepEqual(workbench.cancellationAttempts, [staleExecutionRef]);
});

test("a deferred taskGet response is ignored without ACK or new-epoch contamination", async () => {
  const workbench = new MockWorkbench();
  workbench.resultTexts.push("旧结果", "新结果");
  const getGate = deferred();
  workbench.getGates.push(getGate);
  const subject = controller(workbench);
  const staleGeneration = subject.generate(1);
  await waitFor(() => workbench.getCalls.length === 1);
  const staleExecutionRef = workbench.getCalls[0];
  assert.ok(staleExecutionRef);
  await subject.stop();
  const freshGeneration = subject.generate(1);
  await freshGeneration;
  getGate.resolve();
  await staleGeneration;

  const snapshot = subject.getSnapshot();
  assert.equal(snapshot.session?.phase, "completed");
  assert.equal(snapshot.session?.rounds[0]?.rows[0]?.combined_text, "新结果");
  assert.equal(workbench.acknowledgements.length, 1);
  assert.equal(
    workbench.acknowledgements[0]?.report_ref,
    `terminal-report:${"2".padStart(64, "0")}`,
  );
});

test("a deferred terminal pull ACKs only the returned old report without new-epoch contamination", async () => {
  const workbench = new MockWorkbench();
  workbench.resultTexts.push("旧结果", "新结果");
  const pullGate = deferred();
  workbench.pullGates.push(pullGate);
  const subject = controller(workbench);
  const staleGeneration = subject.generate(1);
  await waitFor(() => workbench.pullCalls.length === 1);
  const staleExecutionRef = workbench.pullCalls[0];
  assert.ok(staleExecutionRef);
  await subject.stop();
  const freshGeneration = subject.generate(1);
  await freshGeneration;
  pullGate.resolve();
  await staleGeneration;

  const snapshot = subject.getSnapshot();
  assert.equal(snapshot.session?.phase, "completed");
  assert.equal(snapshot.session?.rounds[0]?.rows[0]?.combined_text, "新结果");
  await waitFor(() => workbench.acknowledgements.length === 2);
  assert.deepEqual(
    workbench.acknowledgements.map(({ report_ref, disposition }) => ({
      report_ref,
      disposition,
    })),
    [
      {
        report_ref: `terminal-report:${"2".padStart(64, "0")}`,
        disposition: "accepted",
      },
      {
        report_ref: `terminal-report:${staleExecutionRef.slice(-64)}`,
        disposition: "dropped",
      },
    ],
  );
});

for (const uncertainAdmission of [false, true]) {
  test(`detach preserves ${uncertainAdmission ? "unknown" : "accepted"} late admission without cancel or resubmit`, async () => {
    const workbench = new MockWorkbench();
    const admissionGate = deferred();
    workbench.submitGates.push(admissionGate);
    if (uncertainAdmission) {
      const originalSubmit = workbench.taskSubmit.bind(workbench);
      workbench.taskSubmit = async (request) => {
        await originalSubmit(request);
        throw { code: "task_admission_unavailable", retryable: false };
      };
    }
    const subject = controller(workbench);
    let changes = 0;
    subject.subscribe(() => {
      changes += 1;
    });
    const generation = subject.generate(3);
    await waitFor(() => workbench.submissions.length === 1);
    subject.detach();
    const detachedChanges = changes;
    admissionGate.resolve();
    await generation;
    assert.equal(workbench.submissions.length, 1);
    assert.deepEqual(workbench.cancellationAttempts, []);
    assert.deepEqual(workbench.getCalls, []);
    assert.deepEqual(workbench.acknowledgements, []);
    assert.equal(changes, detachedChanges);
    assert.equal(workbench.byExecution.size, 1);
    await assert.rejects(
      subject.generate(1),
      /inspiration_controller_detached/u,
    );
    assert.equal(workbench.submissions.length, 1);
  });
}

test("detach after acceptance ignores a late get and leaves the original report unacknowledged", async () => {
  const workbench = new MockWorkbench();
  const getGate = deferred();
  workbench.getGates.push(getGate);
  const subject = controller(workbench);
  const generation = subject.generate(3);
  await waitFor(() => workbench.getCalls.length === 1);
  const executionRef = workbench.getCalls[0];
  assert.ok(executionRef);
  subject.detach();
  getGate.resolve();
  await generation;
  assert.equal(workbench.submissions.length, 1);
  assert.deepEqual(workbench.cancellationAttempts, []);
  assert.deepEqual(workbench.pullCalls, []);
  assert.deepEqual(workbench.acknowledgements, []);
  assert.equal(workbench.getCalls.length, 1);
  const original = await workbench.terminalReportPull({
    execution_ref: executionRef,
  });
  assert.equal(original.reports[0]?.execution_ref, executionRef);
});

test("detach during terminal pull does not drop the late original report", async () => {
  const workbench = new MockWorkbench();
  const pullGate = deferred();
  workbench.pullGates.push(pullGate);
  const subject = controller(workbench);
  const generation = subject.generate(1);
  await waitFor(() => workbench.pullCalls.length === 1);
  subject.detach();
  pullGate.resolve();
  await generation;
  assert.equal(workbench.submissions.length, 1);
  assert.deepEqual(workbench.cancellationAttempts, []);
  assert.deepEqual(workbench.acknowledgements, []);
  assert.equal(workbench.pullCalls.length, 1);
});

test("detach stops report-read retries without cancelling the original task", async () => {
  const workbench = new MockWorkbench();
  workbench.pullFailuresRemaining = 1;
  const retryGate = deferred();
  let waits = 0;
  const subject = new InspirationGeneratorController({
    template,
    workbench,
    createRequestId: () => "detached-report-read",
    idFactory: new SequenceIds(),
    pollDelayMs: 0,
    wait: async () => {
      waits += 1;
      await retryGate.promise;
    },
  });
  const generation = subject.generate(1);
  await waitFor(() => waits === 1);
  subject.detach();
  retryGate.resolve();
  await generation;
  assert.equal(workbench.pullCalls.length, 1);
  assert.deepEqual(workbench.cancellationAttempts, []);
  assert.deepEqual(workbench.acknowledgements, []);
});

test("detach cannot erase an earlier explicit stop for a late admitted task", async () => {
  const workbench = new MockWorkbench();
  const admissionGate = deferred();
  workbench.submitGates.push(admissionGate);
  const subject = controller(workbench);
  const generation = subject.generate(1);
  await waitFor(() => workbench.submissions.length === 1);
  await subject.stop();
  subject.detach();
  admissionGate.resolve();
  await generation;
  await waitFor(() => workbench.cancellationAttempts.length === 1);
  assert.deepEqual(workbench.cancelled, ["task:" + "1".padStart(64, "0")]);
  assert.equal(workbench.submissions.length, 1);
  assert.deepEqual(workbench.acknowledgements, []);
});

test("detach during single-row regeneration preserves the separately admitted original task", async () => {
  const workbench = new MockWorkbench();
  const subject = controller(workbench);
  await subject.generate(1);
  const round = subject.getSnapshot().session?.rounds[0];
  assert.ok(round);
  const admissionGate = deferred();
  workbench.submitGates.push(admissionGate);
  const regeneration = subject.rejectAndRegenerateRow(round.round_id, "row_1");
  await waitFor(() => workbench.submissions.length === 2);
  subject.detach();
  admissionGate.resolve();
  await regeneration;
  assert.equal(workbench.submissions.length, 2);
  assert.deepEqual(workbench.cancellationAttempts, []);
  assert.equal(workbench.acknowledgements.length, 1);
  assert.equal(workbench.byExecution.size, 2);
});

function imageBinding(assetId: string): ComponentWorkbenchAssetBinding {
  return {
    asset_id: assetId,
    handle: {
      handle_id: `handle_${assetId}`,
      kind: "image",
      mime_type: "image/png",
      display_name: `${assetId}.png`,
      size_bytes: 128,
      sha256: "b".repeat(64),
      expires_at_unix_ms: Date.now() + 60_000,
    },
  };
}

test("passes selected images only as host-issued V2 asset bindings", async () => {
  const binding = imageBinding("asset_1");
  const source = cloneTemplate(template);
  const field = source.fields[0];
  assert.ok(field);
  field.explanation.parts.push({
    kind: "image",
    asset_ref: binding.asset_id,
    binding,
    alt: "参考图",
  });
  const workbench = new MockWorkbench();
  const subject = controller(workbench, source);
  await subject.generate(1);

  assert.deepEqual(workbench.submissions[0]?.asset_bindings, [binding]);
});
