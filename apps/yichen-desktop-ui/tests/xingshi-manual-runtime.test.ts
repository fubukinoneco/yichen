import assert from "node:assert/strict";
import test from "node:test";
import {
  createXingshiFormalRuntime,
  decodeXingshiFormalBridgeRequest,
  dispatchXingshiFormalBridgeRequest,
  XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
} from "../src/platform/xingshi-formal-runtime.js";

test("manual status is an exact owner-injected read facade, not a task-creation API", async () => {
  const base = { source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE, version: 1,
    request_id: "manual-status-test", action: "manual_status", payload: {} };
  for (const payload of [{}, { run_id: "xrun_fixture_1" }]) {
    const decoded = decodeXingshiFormalBridgeRequest({ ...base, payload });
    assert.equal(decoded.status, "accepted");
    if (decoded.status !== "accepted") continue;
    const calls: unknown[] = [];
    const runtime = createXingshiFormalRuntime(async <TRequest, TResponse>(command: string, protocol: string, request: TRequest) => {
      calls.push({ command, protocol, request });
      return { kind: "overview", schema_version: 1, tasks: [] } as TResponse;
    });
    const response = await dispatchXingshiFormalBridgeRequest(decoded.request, runtime);
    assert.equal(response.ok, true);
    assert.deepEqual(calls, [{ command: "xingshi_manual_status", protocol: "xingshi.manual.status", request: payload }]);
  }
  for (const payload of [{ person_id: "other-person" }, { workspace_id: "other-workspace" },
    { run_id: "" }, { run_id: "xrun_fixture_1", task_kind: "daily_event" }, { now: 1234 }]) {
    assert.equal(decodeXingshiFormalBridgeRequest({ ...base, payload }).status, "rejected");
  }
});

test("six manual entries and the separate backup keep the existing typed run_once dispatch", async () => {
  const kinds = ["daily_event", "daily_cognition_and_temporary_knowledge", "daily_relationship_and_organization",
    "weekly_journal", "monthly_journal", "yearly_journal", "monthly_backup"];
  const periods = ["2026-10-11", "2026-10-11", "2026-10-11", "2026-W40", "2026-09", "2025", "2026-10"];
  const calls: unknown[] = [];
  const runtime = createXingshiFormalRuntime(async <TRequest, TResponse>(command: string, protocol: string, request: TRequest) => {
    calls.push({ command, protocol, request });
    return { run_id: "xrun_fixture_1", job_id: "xjob_fixture_1", duplicate: false } as TResponse;
  });
  for (const [index, task_kind] of kinds.entries()) {
    const decoded = decodeXingshiFormalBridgeRequest({ source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE, version: 1,
      request_id: `entry-${index}`, action: "run_once", payload: { task_kind, period_key: periods[index] } });
    assert.equal(decoded.status, "accepted");
    if (decoded.status === "accepted") assert.equal((await dispatchXingshiFormalBridgeRequest(decoded.request, runtime)).ok, true);
  }
  assert.deepEqual(calls, kinds.map((task_kind, index) => ({ command: "xingshi_formal_run_once",
    protocol: "xingshi.formal.run_once", request: { task_kind, period_key: periods[index] } })));
});

test("follow-up retry sends only the original job identity and revision, never run_once", async () => {
  const base = { source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE, version: 1,
    request_id: "followup-retry-test", action: "followup_retry" };
  const payload = { job_id: "xjob_fixture_1", expected_revision: 7 };
  const decoded = decodeXingshiFormalBridgeRequest({ ...base, payload });
  assert.equal(decoded.status, "accepted");
  if (decoded.status !== "accepted") return;
  const calls: unknown[] = [];
  const runtime = createXingshiFormalRuntime(async <TRequest, TResponse>(command: string, protocol: string, request: TRequest) => {
    calls.push({ command, protocol, request });
    return { job_id: payload.job_id, state: "queued", revision: 8 } as TResponse;
  });
  assert.equal((await dispatchXingshiFormalBridgeRequest(decoded.request, runtime)).ok, true);
  assert.deepEqual(calls, [{ command: "xingshi_formal_followup_retry",
    protocol: "xingshi.formal.followup_retry", request: payload }]);
  for (const invalid of [{ ...payload, expected_revision: 0 }, { ...payload, run_id: "xrun_new" },
    { ...payload, person_id: "other-owner" }, { ...payload, source_selection: {} }]) {
    assert.equal(decodeXingshiFormalBridgeRequest({ ...base, payload: invalid }).status, "rejected");
  }
});
