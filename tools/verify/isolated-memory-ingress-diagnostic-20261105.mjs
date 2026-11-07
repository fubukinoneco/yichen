import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { readFile, writeFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import { promisify } from "node:util";

const root = resolve(".validation/beichen-live-20261104-mem03");
const original = JSON.parse(await readFile(join(root, "report.json"), "utf8"));
const source = original.memory_acceptance?.["memory-source-followup"];
assert.equal(source?.status, "failed");
assert.equal(source.failure_code, "isolated_memory.original_public_message_not_ingested_no_maintenance_dispatched");
assert.equal(source.message?.dispatches, 1);
assert.match(source.message.message_id, /^[a-f0-9]{32}$/);
assert.equal(original.memory_acceptance["memory-maintain"], undefined);
const path = join(root, "data/sidecars/beichen", original.identity.person_id,
  "runtime_state/beichen_hub/xingshi_graph/system_events/system_events_2026-11-05.jsonl");
const rows = (await readFile(path, "utf8")).trim().split(/\r?\n/).map((line) => JSON.parse(line));
const failures = rows.filter((row) => row.record_kind === "system" && row.name === "sidecar.host_gateway.failed"
  && row.detail?.error_code === "beichen.connector_ingress_authority_scope_mismatch"
  && row.detail.operation === "beichen.connector_ingress_host.authority_issue" && row.detail.stage === "host.response_error");
assert.ok(failures.length > 0);
const { stdout } = await promisify(execFile)("C:/ProgramData/anaconda3/python.exe",
  ["-m", "tools.verify.isolated-pdi-no-reply-diagnostic-20261105"],
  { windowsHide: true, timeout: 30_000, maxBuffer: 64 * 1024, env: { ...process.env, PYTHONIOENCODING: "utf-8" } });
const report = { kind: "mem03_native_ingress_failure_readonly_20261105", observed_at_utc: new Date().toISOString(),
  live_native_requests: 0, business_writes: 0, model_requests: 0,
  original_source: { status: source.status, failure_code: source.failure_code, phase: source.phase,
    message: source.message, framework: source.framework, ingest_observations: source.ingest_observations,
    maintenance_dispatched: false, source_replayed: false },
  first_party_log: { path, captured_lines: rows.length, matching_failures: failures.length,
    first_at: failures[0].timestamp, last_at: failures.at(-1).timestamp,
    operation: failures[0].detail.operation, stage: failures[0].detail.stage, code: failures[0].detail.error_code,
    request_ids_exported: false, payloads_exported: false },
  source_reconstruction: JSON.parse(stdout),
  conclusion: "Untriggered group is no_reply/memory-write with reply_target=null; native v1 requires its address and route unconditionally.",
  authority_or_bridge_modified: false, sealed_executable_modified: false,
};
await writeFile(join(root, "memory-ingress-readonly.json"), JSON.stringify(report, null, 2) + "\n", { flag: "wx" });
console.log(JSON.stringify(report, null, 2));
