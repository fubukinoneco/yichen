import assert from "node:assert/strict";
import test from "node:test";
import { distribution, resourceInterval } from "./pixel-performance-metrics.mjs";

const sample = (time, cpu = 0, start = "1") => ({ observed_at_ms: time, snapshot_duration_ms: 2,
  logical_cpu_count: 8, missing_process_ids: [], tree: [{ Id: 1, StartTimeTicks: start, CPU: cpu,
    ProcessName: "owned", WorkingSet64: 300, PrivateMemorySize64: 200 }] });

test("CPU uses elapsed time and explicitly separates one core from the whole machine", () => {
  const result = resourceInterval(sample(1000), sample(11000, 1));
  assert.equal(result.one_core_utilization_percent, 10);
  assert.equal(result.machine_normalized_cpu_percent, 1.25);
  assert.equal(result.summed_private_commit_bytes, 200);
});
test("PID reuse and churn never masquerade as a complete low CPU measurement", () => {
  const result = resourceInterval(sample(1000, 3), sample(11000, 1, "2"));
  assert.equal(result.complete_process_set, false);
  assert.equal(result.one_core_utilization_percent, null);
  assert.equal(result.entered_processes.length, 1);
  assert.equal(result.exited_processes.length, 1);
});
test("unknown process CPU and counter regression are rejected, not clamped away", () => {
  assert.throws(() => resourceInterval(sample(1000, 2), sample(11000, 1)));
  assert.throws(() => resourceInterval(sample(1000), sample(1000)));
});
test("raw small sample distribution retains maximum outliers", () => {
  assert.deepEqual(distribution([2, 100, 1, 3]), { count: 4, min: 1, median: 2, p95: 100, max: 100 });
});
