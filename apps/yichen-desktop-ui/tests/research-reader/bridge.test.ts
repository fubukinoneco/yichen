import assert from "node:assert/strict";
import test from "node:test";
import { ReadingWorkbenchBridge, type ManagedReadingTaskOwner } from "../../../../components/system/yichen.research_reader/frontend/workbench-bridge.js";
import type {
  ComponentLlmWorkbenchTool, ComponentWorkbenchTaskSubmitRequest,
  ComponentWorkbenchTaskSubmitResponse, ComponentWorkbenchTerminalReport,
} from "../../src/components/component-standard-tools/llm-workbench.js";

const request: ComponentWorkbenchTaskSubmitRequest = {
  caller_idempotency_key: "request.one", external_task_ref: "reading.one", goal: "Fill the sealed reading target in one task",
  acceptance_contract: { summary: "complete reading package", criteria: ["evidence and all forms"] },
};
const admitted: ComponentWorkbenchTaskSubmitResponse = {
  schema_version: "2.0", operation: "llm.task.submit.result", caller_idempotency_key: "request.one",
  task_port_ref: "component.reader", disposition: "admitted", admitted: true, retryable: false,
  retry_after_unix_ms: null, execution_ref: "execution.one", lifecycle_state: "queued", display: null, error: null,
};
const report: ComponentWorkbenchTerminalReport = {
  schema_version: "terminal-report.v1", report_ref: "report.one", execution_ref: "execution.one", external_task_ref: "reading.one", task_port_ref: "component.reader",
  result_summary: "NOT JSON: never a business payload", terminal_disposition: "completed", finalized_at_unix_ms: 1,
  acceptance_coverage_verified: true, required_evidence_committed: true, structured_self_review_committed: true,
  artifacts: [], artifact_count: 0, artifacts_truncated: false, errors: [], error_count: 0, errors_truncated: false,
  final_record_sha256: "0".repeat(64), report_sha256: "1".repeat(64),
};

function fixture() {
  const calls: string[] = [];
  let executionRef: string | null = null;
  let cancelled = false;
  const owner: ManagedReadingTaskOwner = {
    async loadPrepared() { return { request, executionRef, cancelled, cancelIdempotencyKey: "request.one.cancel" }; },
    async markSubmissionUncertain() { calls.push("intent"); },
    async bindSubmission(_ref, response) { calls.push("binding"); executionRef = response.execution_ref; },
    async revokePublicationIntent() { calls.push("revoke"); cancelled = true; },
    async consumeTerminal(value) { assert.equal(value, report); calls.push("receipt"); return { ackKey: "ack.one", disposition: "accepted" }; },
    async markAcknowledged() { calls.push("acked"); },
  };
  const unavailable = async (): Promise<never> => { throw new Error("not used"); };
  const workbench: ComponentLlmWorkbenchTool = {
    async taskSubmit(value) { calls.push("submit"); assert.equal(value, request); return admitted; },
    taskGet: unavailable, taskList: unavailable,
    async taskCancel() { calls.push("cancel"); return { schema_version: "2.0", operation: "llm.task.cancel.result", caller_idempotency_key: "request.one.cancel", execution_ref: "execution.one", disposition: "cancelling", lifecycle_state: "cancelling", error: null }; },
    async terminalReportPull() { calls.push("pull"); return { schema_version: "2.0", operation: "llm.task.terminal-report.pull.result", reports: [report] }; },
    async terminalReportAck(value) {
      if (value.disposition === "accepted") assert.equal(value.reason, undefined, "accepted ACK forbids reason");
      else assert.ok(value.reason?.trim(), "dropped ACK needs reason");
      calls.push("ack");
      return { schema_version: "2.0", operation: "llm.task.terminal-report.ack.result", caller_idempotency_key: value.caller_idempotency_key, report_ref: value.report_ref, disposition: value.disposition, acknowledged: true, acknowledged_at_unix_ms: 2, error: null };
    },
  };
  return { calls, owner, workbench };
}

test("one goal submits once, concurrent calls coalesce and existing binding is reused", async () => {
  const f = fixture();
  const bridge = new ReadingWorkbenchBridge(f.workbench, f.owner);
  const first = bridge.submit("reading.one");
  assert.equal(first, bridge.submit("reading.one"));
  assert.equal(await first, "execution.one");
  assert.equal(await bridge.submit("reading.one"), "execution.one");
  assert.deepEqual(f.calls, ["intent", "submit", "binding"]);
});

test("terminal receipt commits before ACK; summary is never parsed", async () => {
  const f = fixture();
  await new ReadingWorkbenchBridge(f.workbench, f.owner).consumePending();
  assert.deepEqual(f.calls, ["pull", "receipt", "ack", "acked"]);
});

test("failed domain commit does not ACK", async () => {
  const f = fixture();
  f.owner.consumeTerminal = async () => { throw new Error("database unavailable"); };
  await assert.rejects(new ReadingWorkbenchBridge(f.workbench, f.owner).consumePending(), /database unavailable/);
  assert.deepEqual(f.calls, ["pull"]);
});

test("revoked intent prevents submission and an existing execution is cancelled", async () => {
  const f = fixture();
  const bridge = new ReadingWorkbenchBridge(f.workbench, f.owner);
  await bridge.cancel("reading.one");
  await assert.rejects(bridge.submit("reading.one"), /intent_revoked/);
  assert.deepEqual(f.calls, ["revoke"]);
  const g = fixture();
  const active = new ReadingWorkbenchBridge(g.workbench, g.owner);
  await active.submit("reading.one");
  await active.cancel("reading.one");
  assert.deepEqual(g.calls, ["intent", "submit", "binding", "revoke", "cancel"]);
});

test("transport ambiguity retries same persisted request, never invents another goal", async () => {
  const f = fixture();
  let tries = 0;
  const workbench: ComponentLlmWorkbenchTool = { ...f.workbench, taskSubmit: async (value) => {
    assert.equal(value, request);
    if (++tries === 1) throw new Error("connection lost");
    return admitted;
  } };
  const bridge = new ReadingWorkbenchBridge(workbench, f.owner);
  await assert.rejects(bridge.submit("reading.one"), /connection lost/);
  assert.equal(await bridge.submit("reading.one"), "execution.one");
  assert.equal(tries, 2);
});
