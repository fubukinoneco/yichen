import assert from "node:assert/strict";
import test from "node:test";
import type {
  ComponentLlmWorkbenchHandle, ComponentWorkbenchTaskSummary, ComponentWorkbenchTerminalReport,
  ComponentWorkbenchReadiness,
} from "../src/platform/component-llm-workbench-runtime.js";
import type { ComponentWorkbenchRemoteTaskListResponse } from "../src/platform/component-workbench-remote-recovery.js";
import { ComponentWorkbenchRecovery, componentRecoveryPage } from "../src/components/component-workbench-recovery.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import { acquireComponentInstanceResource, disposeComponentInstanceResources,
  componentInstanceResourceCount } from "../src/components/component-instance-resource-owner.js";

const ref = "task:" + "a".repeat(64);
const reportRef = "report:" + "b".repeat(64);
const cursor = "cursor:" + "c".repeat(64) + ":" + "d".repeat(64);

function page(): ComponentWorkbenchRemoteTaskListResponse {
  return { schema_version: "2.0", operation: "llm.task.list.result", tasks: [], next_cursor: null,
    source_incomplete: false, admissions: [{ schema_version: "2.0", operation: "llm.task.admission-status.result",
      caller_idempotency_key: "original-key", task_port_ref: "port:llm-workbench-remote-component-v2",
      execution_ref: ref, state: "unknown", dispatch_phase: "unknown", worker_submitted: null,
      error: { code: "task_admission_unknown", message: "Unknown", retryable: false }, display: null }] };
}

const report: ComponentWorkbenchTerminalReport = {
  schema_version: "terminal-report.v1", report_ref: reportRef, execution_ref: ref, external_task_ref: null,
  task_port_ref: "port:llm-workbench-remote-component-v2", result_summary: "Original shared member result",
  terminal_disposition: "completed", finalized_at_unix_ms: 100, acceptance_coverage_verified: true,
  required_evidence_committed: true, structured_self_review_committed: true, artifacts: [], artifact_count: 0,
  artifacts_truncated: false, errors: [], error_count: 0, errors_truncated: false,
  final_record_sha256: "e".repeat(64), report_sha256: "f".repeat(64),
};
type Tool = Pick<ComponentLlmWorkbenchHandle, "taskList" | "taskGet" | "taskCancel" | "terminalReportPull" | "terminalReportAck" | "subscribeReadiness">;
function tool(overrides: Partial<Tool> = {}): Tool {
  return {
    taskList: async () => page(),
    taskGet: async (request) => ({ schema_version: "2.0", operation: "llm.task.get.result",
      execution_ref: request.execution_ref, disposition: "not_found", task: null, error: null }),
    taskCancel: async (request) => ({ schema_version: "2.0", operation: "llm.task.cancel.result",
      caller_idempotency_key: request.caller_idempotency_key, execution_ref: request.execution_ref,
      disposition: "not_found", lifecycle_state: null, error: null }),
    terminalReportPull: async () => ({ schema_version: "2.0", operation: "llm.task.terminal-report.pull.result", reports: [] }),
    terminalReportAck: async (request) => ({ schema_version: "2.0", operation: "llm.task.terminal-report.ack.result",
      caller_idempotency_key: request.caller_idempotency_key, report_ref: request.report_ref,
      disposition: request.disposition, acknowledged: true, acknowledged_at_unix_ms: 100, error: null }),
    ...overrides,
  };
}

test("recovery mount is singleflight and an empty scan page advances only by manual intent", async () => {
  let calls = 0;
  let resolve!: (value: ComponentWorkbenchRemoteTaskListResponse) => void;
  const first = new Promise<ComponentWorkbenchRemoteTaskListResponse>((done) => { resolve = done; });
  const recovery = new ComponentWorkbenchRecovery(tool({ taskList: async (filters) => {
    calls += 1;
    assert.equal(filters?.limit, 25);
    if (calls === 1) return first;
    assert.equal(filters?.cursor, cursor);
    return page();
  } }));
  const mounted = recovery.start();
  assert.equal(recovery.start(), mounted);
  resolve({ ...page(), admissions: [], next_cursor: cursor });
  await mounted;
  assert.equal(calls, 1);
  assert.equal(recovery.getSnapshot().rows.length, 0);
  assert.equal(recovery.getSnapshot().nextCursor, cursor);
  await recovery.nextPage();
  assert.equal(calls, 2);
  assert.equal(recovery.getSnapshot().rows[0]?.admission?.caller_idempotency_key, "original-key");
  recovery.dispose();
});

test("recovery keeps original current and admission facts in one bounded row without inventing running", () => {
  const current: ComponentWorkbenchTaskSummary = { execution_ref: ref,
    task_port_ref: "port:llm-workbench-remote-component-v2", lifecycle_state: "queued", phase: null,
    terminal_disposition: null, display: { display_locale: "zh-CN", display_name: "Answer", display_title: "Original title" },
    created_at_unix_ms: 1, updated_at_unix_ms: 1 };
  const incomplete: ComponentWorkbenchRemoteTaskListResponse = {
    ...page(), tasks: [current], source_incomplete: true,
  };
  const observed = componentRecoveryPage(incomplete);
  assert.equal(observed.rows.length, 1);
  assert.equal(observed.rows[0]?.task, current);
  assert.equal(observed.rows[0]?.admission?.state, "unknown");
  assert.equal(observed.sourceIncomplete, true);
  assert.equal(componentRecoveryPage(page()).rows[0]?.task, null);
  assert.equal(componentRecoveryPage({ schema_version: "2.0", operation: "llm.task.list.result",
    tasks: [current], next_cursor: null }).sourceIncomplete, false);
});

test("closing recovery drops late display reads without cancel, acknowledge or follow-up report requests", async () => {
  let resolve!: (value: ComponentWorkbenchRemoteTaskListResponse) => void;
  let effects = 0;
  const deferred = new Promise<ComponentWorkbenchRemoteTaskListResponse>((done) => { resolve = done; });
  const recovery = new ComponentWorkbenchRecovery(tool({ taskList: () => deferred,
    taskCancel: async () => { effects += 1; throw new Error("must not cancel"); },
    terminalReportAck: async () => { effects += 1; throw new Error("must not ack"); },
    terminalReportPull: async () => { effects += 1; throw new Error("must not follow up"); } }));
  let notifications = 0;
  recovery.subscribe(() => { notifications += 1; });
  const mounted = recovery.start();
  recovery.dispose();
  resolve(page());
  await mounted;
  await recovery.inspect(ref);
  await recovery.cancel(ref);
  assert.equal(effects, 0);
  assert.equal(notifications, 1);
  assert.equal(recovery.getSnapshot().rows.length, 0);
});

test("an original member report is read and explicitly acknowledged without reconstructing or submitting a task", async () => {
  let reads = 0, acknowledgements = 0;
  const recovery = new ComponentWorkbenchRecovery(tool({ terminalReportPull: async (request) => {
    reads += 1;
    assert.equal(request?.execution_ref, ref);
    assert.equal(request?.limit, 1);
    return { schema_version: "2.0", operation: "llm.task.terminal-report.pull.result", reports: [report] };
  }, terminalReportAck: async (request) => {
    acknowledgements += 1;
    assert.equal(request.report_ref, reportRef);
    return { schema_version: "2.0", operation: "llm.task.terminal-report.ack.result", ...request,
      acknowledged: true, acknowledged_at_unix_ms: 100, error: null };
  } }));
  await recovery.start();
  await recovery.inspect(ref);
  assert.equal(recovery.getSnapshot().report, report);
  assert.equal(reads, 1);
  assert.equal(acknowledgements, 0);
  await recovery.acknowledge();
  assert.equal(acknowledgements, 1);
  recovery.dispose();
});

test("uncertain cancellation retries keep the original action key and never resubmit", async () => {
  const keys: string[] = [];
  const recovery = new ComponentWorkbenchRecovery(tool({ taskCancel: async (request) => {
    keys.push(request.caller_idempotency_key);
    throw new Error("remote.mutation_effect_uncertain");
  } }));
  await recovery.start();
  await recovery.cancel(ref);
  assert.equal(keys.length, 1);
  await recovery.cancel(ref);
  assert.equal(keys.length, 2);
  assert.equal(keys[0], keys[1]);
  assert.equal(recovery.getSnapshot().rows[0]?.admission?.state, "unknown");
  recovery.dispose();
});

test("invalid recovery heads and mismatched original reports fail explicitly instead of claiming an empty recovered source", async () => {
  const recovery = new ComponentWorkbenchRecovery(tool({ taskList: async () => ({ ...page(),
    admissions: page().admissions.map((admission) => ({ ...admission, execution_ref: "owner-global-reference" })) }) }));
  await recovery.start();
  assert.equal(recovery.getSnapshot().phase, "failed");
  assert.notEqual(recovery.getSnapshot().error, null);
  recovery.dispose();
  const reportRecovery = new ComponentWorkbenchRecovery(tool({ terminalReportPull: async () => ({
    schema_version: "2.0", operation: "llm.task.terminal-report.pull.result",
    reports: [{ ...report, execution_ref: "task:" + "0".repeat(64) }] }) }));
  await reportRecovery.start();
  await reportRecovery.inspect(ref);
  assert.equal(reportRecovery.getSnapshot().report, null);
  assert.match(reportRecovery.getSnapshot().error ?? "", /引用不一致/);
  reportRecovery.dispose();
});

const ready = (revision = 1, generation = 1): ComponentWorkbenchReadiness => ({
  revision, generation, available: true, sourceCurrent: true,
});
const unavailable = (code = "llm.workbench.not_ready") => new DesktopRuntimeError(code, "1".repeat(32));

function readinessTool(overrides: Partial<Tool> = {}) {
  const listeners: Array<(edge: ComponentWorkbenchReadiness) => void> = [];
  const counts = { subscribe: 0, stop: 0, list: 0, get: 0, cancel: 0, pull: 0, ack: 0, submit: 0 };
  const implementation = tool(overrides);
  const value: ComponentLlmWorkbenchHandle = {
    ...implementation,
    subscribeReadiness: async (listener) => {
      counts.subscribe += 1;
      listeners.push(listener);
      return () => { counts.stop += 1; };
    },
    taskList: (request) => { counts.list += 1; return implementation.taskList(request); },
    taskGet: (request) => { counts.get += 1; return implementation.taskGet(request); },
    taskCancel: (request) => { counts.cancel += 1; return implementation.taskCancel(request); },
    terminalReportPull: (request) => { counts.pull += 1; return implementation.terminalReportPull(request); },
    terminalReportAck: (request) => { counts.ack += 1; return implementation.terminalReportAck(request); },
    taskSubmit: async () => { counts.submit += 1; throw new Error("must not submit"); },
  };
  return { value, counts, send: (edge: ComponentWorkbenchReadiness, subscription = listeners.length - 1) => {
    listeners[subscription]?.(edge);
  } };
}

test("cold unavailable recovery waits without idle calls, then reads once on the original ready edge", async () => {
  let available = false;
  const source = readinessTool({ taskList: async () => {
    if (!available) throw unavailable("llm.workbench.runtime_unavailable");
    return page();
  } });
  const recovery = new ComponentWorkbenchRecovery(source.value);
  await recovery.start();
  assert.equal(recovery.getSnapshot().phase, "waiting");
  assert.equal(recovery.getSnapshot().errorCode, "llm.workbench.runtime_unavailable");
  assert.equal(recovery.getSnapshot().errorTraceId, "1".repeat(32));
  assert.doesNotMatch(recovery.getSnapshot().error ?? "", /Desktop runtime command failed/);
  await recovery.start();
  assert.equal(source.counts.list, 1);
  available = true;
  source.send(ready());
  await recovery.start();
  assert.equal(recovery.getSnapshot().phase, "ready");
  source.send(ready());
  source.send(ready(2));
  await recovery.start();
  assert.deepEqual(source.counts, { subscribe: 1, stop: 0, list: 2, get: 0, cancel: 0, pull: 0, ack: 0, submit: 0 });
  recovery.dispose();
  assert.equal(source.counts.stop, 1);
});

test("a ready edge arriving before the original not-ready response is consumed once, not lost or looped", async () => {
  let reject!: (reason: unknown) => void;
  let reads = 0;
  const first = new Promise<ReturnType<typeof page>>((_resolve, fail) => { reject = fail; });
  const source = readinessTool({ taskList: async () => {
    reads += 1;
    if (reads === 1) return first;
    throw unavailable();
  } });
  const recovery = new ComponentWorkbenchRecovery(source.value);
  const mounted = recovery.start();
  await Promise.resolve();
  assert.equal(source.counts.list, 1);
  source.send(ready());
  assert.equal(source.counts.list, 1);
  reject(unavailable());
  await mounted;
  await recovery.start();
  assert.equal(source.counts.list, 2);
  assert.equal(recovery.getSnapshot().phase, "waiting");
  source.send(ready());
  source.send(ready(2));
  source.send(ready(100, 0));
  await recovery.start();
  assert.equal(source.counts.list, 2, "no duplicate or stale-generation retry");
  recovery.dispose();
});

test("authorization, identity and unknown failures stay failed across readiness events", async () => {
  for (const error of [unavailable("llm.workbench.unauthorized"), unavailable("identity.authentication_required"),
    new Error("llm.workbench.not_ready raw secret payload"), { code: "llm.workbench.not_ready" }]) {
    const source = readinessTool({ taskList: async () => { throw error; } });
    const recovery = new ComponentWorkbenchRecovery(source.value);
    await recovery.start();
    source.send(ready());
    source.send({ ...ready(2), available: false });
    source.send(ready(3, 2));
    await recovery.start();
    assert.equal(source.counts.list, 1);
    assert.equal(recovery.getSnapshot().phase, "failed");
    assert.doesNotMatch(recovery.getSnapshot().error ?? "", /raw secret payload/);
    recovery.dispose();
  }
});

test("subscription settles before the first read, and a hidden pending subscription is released without reading", async () => {
  let settle!: (stop: () => void) => void;
  let reads = 0, stops = 0;
  const recovery = new ComponentWorkbenchRecovery(tool({
    subscribeReadiness: () => new Promise((resolve) => { settle = resolve; }),
    taskList: async () => { reads += 1; return page(); },
  }));
  const mounted = recovery.start();
  assert.equal(reads, 0);
  recovery.stop();
  settle(() => { stops += 1; });
  await mounted;
  assert.equal(stops, 1);
  assert.equal(reads, 0);
  const reopened = recovery.start();
  settle(() => { stops += 1; });
  await reopened;
  assert.equal(reads, 1);
  recovery.dispose();
  assert.equal(stops, 2);
});

test("an original source change invalidates a late list and never substitutes a new person's source", async () => {
  let resolve!: (value: ReturnType<typeof page>) => void;
  const first = new Promise<ReturnType<typeof page>>((done) => { resolve = done; });
  const source = readinessTool({ taskList: () => first });
  const recovery = new ComponentWorkbenchRecovery(source.value);
  const mounted = recovery.start();
  await Promise.resolve();
  source.send({ ...ready(), sourceCurrent: false });
  source.send(ready(2, 2));
  resolve(page());
  await mounted;
  await recovery.refresh();
  assert.equal(source.counts.list, 1);
  assert.equal(recovery.getSnapshot().rows.length, 0);
  assert.equal(recovery.getSnapshot().errorCode, "llm.workbench.identity_changed");
  recovery.dispose();
});

test("manager replacement discards the old read and old generation edges, then keeps the new page", async () => {
  let resolveOld!: (value: ReturnType<typeof page>) => void;
  const old = new Promise<ReturnType<typeof page>>((done) => { resolveOld = done; });
  let reads = 0;
  const source = readinessTool({ taskList: async () => ++reads === 1 ? old : page() });
  const recovery = new ComponentWorkbenchRecovery(source.value);
  const mounted = recovery.start();
  source.send(ready());
  await Promise.resolve();
  source.send(ready(2, 2));
  await recovery.refresh();
  const current = recovery.getSnapshot();
  source.send({ ...ready(999, 1), available: false });
  resolveOld({ ...page(), admissions: [], next_cursor: cursor });
  await mounted;
  assert.equal(source.counts.list, 2);
  assert.equal(recovery.getSnapshot(), current);
  assert.equal(current.phase, "ready");
  assert.equal(current.nextCursor, null);
  assert.equal(current.rows[0]?.admission?.caller_idempotency_key, "original-key");
  recovery.dispose();
});

test("restart edges refresh only the list, never replay report pull, cancel, ACK or submit", async () => {
  const source = readinessTool({ terminalReportPull: async () => { throw unavailable(); } });
  const recovery = new ComponentWorkbenchRecovery(source.value);
  const mounted = recovery.start();
  source.send(ready());
  await mounted;
  await recovery.inspect(ref);
  assert.equal(source.counts.pull, 1);
  source.send({ ...ready(2), available: false });
  assert.equal(recovery.getSnapshot().rows.length, 0);
  assert.equal(source.counts.list, 1);
  source.send(ready(3, 2));
  await recovery.start();
  assert.deepEqual(source.counts, { subscribe: 1, stop: 0, list: 2, get: 1, cancel: 0, pull: 1, ack: 0, submit: 0 });
  recovery.dispose();
});

test("hidden projections stop readiness and discard old work; reopening subscribes and reads once", async () => {
  const source = readinessTool();
  const recovery = new ComponentWorkbenchRecovery(source.value);
  const closeFirst = recovery.attach();
  const closeSecond = recovery.attach();
  await recovery.start();
  closeFirst();
  assert.equal(source.counts.stop, 0);
  closeSecond();
  assert.equal(source.counts.stop, 1);
  source.send(ready());
  assert.equal(source.counts.list, 1);
  const closeReopened = recovery.attach();
  await recovery.start();
  source.send({ ...ready(2), available: false }, 0);
  assert.equal(recovery.getSnapshot().phase, "ready");
  assert.equal(source.counts.subscribe, 2);
  assert.equal(source.counts.list, 2);
  closeReopened();
  recovery.dispose();
  assert.equal(source.counts.stop, 2);
});

test("existing source teardown fences old reads and hidden reopening across the same instance resource key", async () => {
  const componentId = "yichen.inspiration_generator", instanceId = "source-recovery-same-instance";
  const workspaceA = "opaque/source:old|".padEnd(512, "a");
  const workspaceB = "opaque/source:new|".padEnd(512, "b");
  let resolveOld!: (value: ReturnType<typeof page>) => void;
  const oldRead = new Promise<ReturnType<typeof page>>((done) => { resolveOld = done; });
  const oldSource = readinessTool({ taskList: () => oldRead });
  const nextSource = readinessTool();
  const acquire = (source: ReturnType<typeof readinessTool>, personId: string, workspaceId: string) =>
    acquireComponentInstanceResource(componentId, instanceId, "workbench.task_recovery.v1", () => {
      const value = new ComponentWorkbenchRecovery(source.value, { personId, workspaceId });
      return { value, dispose: () => value.dispose() };
    });
  const oldLease = acquire(oldSource, "person-old", workspaceA);
  const oldMounted = oldLease.value.start();
  await Promise.resolve();
  // The existing auth/workspace controller performs this before publishing a changed source.
  disposeComponentInstanceResources(instanceId);
  const nextLease = acquire(nextSource, "person-new", workspaceB);
  await nextLease.value.start();
  const current = nextLease.value.getSnapshot();
  assert.notEqual(nextLease.value, oldLease.value);
  assert.equal(nextLease.value.matchesSource("person-new", workspaceB), true);
  assert.equal(nextLease.value.matchesSource("person-old", workspaceA), false);
  resolveOld({ ...page(), admissions: [], next_cursor: cursor });
  await oldMounted;
  await oldLease.value.start();
  oldSource.send(ready());
  assert.equal(nextLease.value.getSnapshot(), current);
  assert.equal(nextSource.counts.list, 1);
  assert.equal(oldSource.counts.list, 1);
  assert.equal(oldSource.counts.stop, 1);
  assert.equal(componentInstanceResourceCount(componentId, instanceId), 1);
  oldLease.release();
  assert.equal(nextSource.counts.stop, 0);
  nextLease.release();
  assert.equal(nextSource.counts.stop, 1);
  assert.equal(componentInstanceResourceCount(componentId, instanceId), 0);
});
