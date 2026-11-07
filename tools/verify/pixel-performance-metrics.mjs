import assert from "node:assert/strict";

export function distribution(values) {
  assert.ok(values.length > 0 && values.every(Number.isFinite));
  const sorted = [...values].sort((a, b) => a - b);
  const percentile = (p) => sorted[Math.min(sorted.length - 1, Math.ceil(p * sorted.length) - 1)];
  return { count: values.length, min: sorted[0], median: percentile(0.5), p95: percentile(0.95), max: sorted.at(-1) };
}

const processKey = (process) => `${process.Id}:${process.StartTimeTicks}`;

export function resourceInterval(before, after) {
  const elapsedMs = after.observed_at_ms - before.observed_at_ms;
  assert.ok(elapsedMs > 0 && before.logical_cpu_count === after.logical_cpu_count && after.logical_cpu_count > 0);
  const previous = new Map(before.tree.map((process) => [processKey(process), process]));
  const current = new Map(after.tree.map((process) => [processKey(process), process]));
  const entered = [...current.keys()].filter((key) => !previous.has(key));
  const exited = [...previous.keys()].filter((key) => !current.has(key));
  const processes = [];
  for (const [key, process] of current) {
    if (!previous.has(key)) continue;
    const cpu = process.CPU - previous.get(key).CPU;
    assert.ok(Number.isFinite(cpu) && cpu >= 0, "Invalid cumulative process CPU sample");
    processes.push({ id: process.Id, name: process.ProcessName, start_time_ticks: process.StartTimeTicks,
      cpu_seconds: cpu, working_set_bytes: process.WorkingSet64, private_bytes: process.PrivateMemorySize64 });
  }
  const cpuSeconds = processes.reduce((sum, process) => sum + process.cpu_seconds, 0);
  const complete = entered.length === 0 && exited.length === 0 && before.missing_process_ids.length === 0 && after.missing_process_ids.length === 0;
  return {
    elapsed_ms: elapsedMs, snapshot_duration_ms: [before.snapshot_duration_ms, after.snapshot_duration_ms],
    logical_cpu_count: after.logical_cpu_count, complete_process_set: complete,
    entered_processes: entered, exited_processes: exited,
    missing_process_ids: [before.missing_process_ids, after.missing_process_ids],
    observed_cpu_seconds: cpuSeconds,
    one_core_utilization_percent: complete ? cpuSeconds * 100000 / elapsedMs : null,
    machine_normalized_cpu_percent: complete ? cpuSeconds * 100000 / elapsedMs / after.logical_cpu_count : null,
    persistent_process_cpu_lower_bound_one_core_percent: cpuSeconds * 100000 / elapsedMs,
    process_count: after.tree.length,
    summed_working_set_bytes: after.tree.reduce((sum, process) => sum + process.WorkingSet64, 0),
    summed_private_commit_bytes: after.tree.reduce((sum, process) => sum + process.PrivateMemorySize64, 0),
    processes,
  };
}
