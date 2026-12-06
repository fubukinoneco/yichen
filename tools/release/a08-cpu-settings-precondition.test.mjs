import assert from "node:assert/strict";
import { join } from "node:path";
import test from "node:test";
import { assertPreparedState } from "../../.tmp/complete-a08-cpu-settings-20261103.mjs";
import { installedCpuChannelDigest } from "../verify/internal-release-owner-readback.mjs";
import { A08, ROOT } from "./finish-internal-release-stages.mjs";

function fixture() {
  const identity = { person_id: "a".repeat(64), device_id: "b".repeat(32), workspace_id: "c".repeat(32) };
  const process = { pid: 65996, creation_ticks_utc: "639292796367782234",
    executable: join(ROOT, ".validation/u011-target-a04/installed-baseline/yichen.exe") };
  const cpu = { channel_id: "gpt_sovits_minimal", enabled: true, options: { references: { "official-base": {
    audio: "references/reference-" + "d".repeat(32) + ".wav" } } } };
  const source = { kind: "internal_release_short_layout_cpu_acceptance", status: "HOLD_failed_or_unknown_no_replay",
    counters: { app_starts: 1, identity_creates: 1, normal_exit_dispatches: 0, seed_replays: 0, model_chat_calls: 0, business_retries: 0 },
    application_process: process, registration: { identity } };
  const failed = { kind: "installed_fresh_cpu_speech_acceptance", status: "failed", attempts: [],
    http_failure: { method: "POST", path: "/api/settings", http_status: 400, code: "invalid_request", outcome: "rejected" },
    configuration_requested_sha256: installedCpuChannelDigest(cpu), reference: { imported: { audio: cpu.options.references["official-base"].audio } } };
  return [source, failed, { ...identity, process, build_id: A08.build_id }, { channels: [cpu] },
    { roles: { primary_chat: null, tts: null }, personality_model: { user_max_concurrency: 1 } }];
}

test("one-off continuation binds the same process and only the acknowledged reference/channel with no synthesis", () => {
  const values = fixture(), before = structuredClone(values); assertPreparedState(...values); assert.deepEqual(values, before);
});
test("one-off continuation refuses unknown outcomes, any prior synthesis, replacement App or already-configured primary", () => {
  for (const change of [
    (v) => { v[1].http_failure.outcome = "unknown"; }, (v) => { v[1].attempts.push({}); },
    (v) => { v[2].process = { ...v[2].process, pid: 1 }; }, (v) => { v[3].channels[0].options.references["official-base"].audio = "changed"; },
    (v) => { v[4].roles.primary_chat = { enabled: true }; }, (v) => { v[4].personality_model.user_max_concurrency = 2; },
  ]) { const values = fixture(); change(values); assert.throws(() => assertPreparedState(...values)); }
});
