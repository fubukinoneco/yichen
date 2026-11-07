import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { lstat, mkdtemp, mkdir, readFile, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { connect } from "node:net";
import { basename, dirname, join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { afterUpgrade, assertOnlyLocalChannel, beforeUpgrade, candidateInventory, configuredSeedContinuationSample, EVIDENCE_CLASS, jsonRequest,
  loadNativeOwnerModels, MODEL, OwnerModel, ownerConversationRequestId, validateOwnerConversationTerminal, validateReadonlyDiscoveryFailure,
  readNativePersistentOwners, seedNativePersistentOwners, specimen, startProvider, toolOutput, waitForOwnerFrontend } from "./internal-release-owner-readback.mjs";
import { assertSavedOwnerConfiguration, readSavedOwnerConfiguration, savedConfigurationSummary, seedSavedOwnerConfiguration } from "./internal-release-owner-readback.mjs";
import { downloadInstalledSpeechAttachment, INSTALLED_CPU_SPEECH_ENV, installedSpeechWaveMetrics, runOptionalInstalledCpuSpeech, runFreshInstalledCpuSpeech,
  VOICE_TEST_CONFIG_ENV, waitForOwnerWorkbench, observeUpgradeOwnerInitialization, bindSeedForProgramUpdate, closeOwnedVerificationResources, observeInstalledCpuWorker,
  completeFreshCpuAfterRolePrecondition, seedManagedUpdateNotebook, readManagedUpdateNotebook, runManagedNotebookCpuSpeech } from "./internal-release-owner-readback.mjs";

test("owner conversation IDs satisfy the real empty-context bridge prefix for both phases", () => {
  for (const phase of ["seed", "readback"]) {
    const first = ownerConversationRequestId(phase), second = ownerConversationRequestId(phase);
    assert.match(first, new RegExp(`^conversation-internal-owner-${phase}-[a-f0-9]{24}$`));
    assert.ok(first.length <= 128); assert.notEqual(first, second);
  }
  assert.throws(() => ownerConversationRequestId("other"), /conversation_phase_invalid/);
});

test("public terminal delivery binds request and session without inventing a person field", () => {
  const intent = { request_id: "conversation-internal-owner-seed-" + "a".repeat(24), session_id: "internal-owner-session" };
  const delivery = { delivery_id: intent.request_id, session_id: intent.session_id,
    updates: [{ request_id: intent.request_id, kind: "status" }, { request_id: intent.request_id, kind: "completed" }] };
  assert.doesNotThrow(() => validateOwnerConversationTerminal(delivery, intent)); assert.ok(!Object.hasOwn(delivery, "person_id"));
  for (const change of [
    (value) => { value.delivery_id = "wrong"; }, (value) => { value.session_id = "wrong"; },
    (value) => { value.updates[0].request_id = "wrong"; }, (value) => { value.updates.at(-1).kind = "failed"; },
    (value) => { value.updates = []; },
  ]) { const value = structuredClone(delivery); change(value); assert.throws(() => validateOwnerConversationTerminal(value, intent), /terminal_not_completed/); }
});

test("configured seed continuation requires the original empty pre-model failure and the unchanged selected local fixture", () => {
  const nonce = "e24fc79a9bcc1f1c08dbf55e", channelId = `internal_owner_${nonce}`;
  const fixture = { failure: { evidence_class: EVIDENCE_CLASS, state: "held_no_replay", error_code: "owner_readback.request_rejected",
    provider_closed: true, provider_failure_code: null, local_provider_audit: [], owner_evidence: { seed: {}, readback: {} } },
  catalog: { channels: [{ channel_id: channelId, enabled: true, base_url: "http://127.0.0.1:12345/v1",
    adapter: "openai", provider_id: "synthetic_internal_owner", auth_kind: "bearer", models: [{ model_id: MODEL, provider_model: MODEL }] }] },
  settings: { roles: { primary_chat: { channel_id: channelId, model_id: MODEL } } } };
  const run = (value, sampleNonce = nonce, id = channelId) => configuredSeedContinuationSample(value.failure, value.catalog, value.settings, sampleNonce, id);
  assert.deepEqual(run(fixture), specimen(nonce));
  const invalid = [
    (value) => { value.failure.state = "seed_completed"; },
    (value) => { value.failure.error_code = "owner_readback.transport_unknown_no_replay"; },
    (value) => { value.failure.provider_closed = false; },
    (value) => { value.failure.provider_failure_code = "owner_readback.provider_failed"; },
    (value) => { value.failure.local_provider_audit.push({ step: 1 }); },
    (value) => { value.failure.owner_evidence.seed.note = "already written"; },
    (value) => { value.failure.owner_evidence.readback.memory = "already read"; },
    (value) => { value.catalog.channels.push(structuredClone(value.catalog.channels[0])); },
    (value) => { value.catalog.channels.push({ channel_id: "another", enabled: true }); },
    (value) => { value.catalog.channels[0].base_url = "http://192.0.2.1:12345/v1"; },
    (value) => { value.catalog.channels[0].provider_id = "another"; },
    (value) => { value.catalog.channels[0].models[0].provider_model = "another"; },
    (value) => { value.settings.roles.primary_chat.channel_id = "another"; },
    (value) => { value.settings.roles.primary_chat.model_id = "another"; },
  ];
  for (const mutate of invalid) { const value = structuredClone(fixture); mutate(value); assert.throws(() => run(value), /owner_readback\./); }
  assert.throws(() => run(fixture, "wrong"), /fixture_binding_invalid/);
  assert.throws(() => run(fixture, nonce, "internal_owner_another"), /fixture_binding_invalid/);
});

test("owner HTTP failure journal retains safe phase and timing but no request or response detail", async (t) => {
  const journal = [];
  t.mock.method(globalThis, "fetch", async () => new Response(JSON.stringify({ error: { code: "beichen.conversation_request_invalid",
    message: "not-retained-response-detail" }, token: "not-retained-response-token" }), { status: 400 }));
  const expected = { method: "POST", path: "/api/agent/v1/beichen/conversation/send", outcome: "rejected", phase: "response_validate",
    http_status: 400, code: "beichen.conversation_request_invalid", error_name: "Error" };
  await assert.rejects(jsonRequest("http://127.0.0.1:12345/api/agent/v1/beichen/conversation/send?not-retained-query=value",
    { method: "POST", headers: { Authorization: "not-retained-header" }, body: { text: "not-retained-body" }, journal }),
  (error) => {
    assert.equal(error.message, "owner_readback.request_rejected");
    assert.ok(Number.isSafeInteger(error.httpObservation.elapsed_ms) && error.httpObservation.elapsed_ms >= 0);
    const { elapsed_ms, ...observed } = error.httpObservation;
    assert.deepEqual(observed, expected); return true;
  });
  const { elapsed_ms, ...observed } = journal[0];
  assert.deepEqual(observed, expected);
  assert.ok(!JSON.stringify(journal).includes("not-retained"));
});

test("frontend readiness waits only for a bound known cold-start rejection", async () => {
  let clock = 0;
  let calls = 0;
  const ready = { url: "http://127.0.0.1:1234/" };
  const context = { call: async (...args) => {
    assert.deepEqual(args, ["beichen_frontend_embed_info", "beichen.frontend_embed_info", { force: false }]);
    if (++calls === 3) return ready;
    throw Object.assign(new Error("beichen.frontend_embed_info: beichen.not_ready"), { semantic: true, commandBindingValid: true });
  } };
  assert.equal(await waitForOwnerFrontend(context, { now: () => clock, pause: async (ms) => { clock += ms; }, timeoutMs: 2000 }), ready);
  assert.equal(calls, 3);
  assert.equal(clock, 2000);
});

test("frontend readiness does not retry unknown or unrelated errors and stops at its bound", async () => {
  for (const fields of [{ semantic: false, commandBindingValid: true }, { semantic: true, commandBindingValid: false },
    { semantic: true, commandBindingValid: true, message: "beichen.frontend_embed_info: other_error" }]) {
    const error = Object.assign(new Error("beichen.frontend_embed_info: beichen.not_ready"), fields);
    let calls = 0;
    await assert.rejects(waitForOwnerFrontend({ call: async () => { calls++; throw error; } }), (received) => received === error);
    assert.equal(calls, 1);
  }
  let clock = 0;
  let calls = 0;
  await assert.rejects(waitForOwnerFrontend({ call: async () => {
    calls++;
    throw Object.assign(new Error("beichen.frontend_embed_info: beichen.not_ready"), { semantic: true, commandBindingValid: true });
  } }, { now: () => clock, pause: async (ms) => { clock += ms; }, timeoutMs: 1000 }), /frontend_readiness_timeout/);
  assert.equal(calls, 2);
});

test("frontend readiness bounds alternating not-ready and pre-admission busy without inventing envelope binding or writes", async () => {
  let clock = 0, calls = 0;
  const report = { commands: [] }, errors = [], ready = { url: "http://127.0.0.1:1234/" };
  const context = { report, call: async (...args) => {
    assert.deepEqual(args, ["beichen_frontend_embed_info", "beichen.frontend_embed_info", { force: false }]);
    calls++;
    if (calls === 3) return ready;
    const code = calls === 1 ? "beichen.not_ready" : "beichen.operation_busy";
    report.commands.push({ command: "beichen.frontend_embed_info", command_id: `upgrade-${String(calls).padStart(16, "0")}`,
      trace_id: "a".repeat(32), started_at_unix_ms: clock, outcome: "rejected", stage: "submitted", code, elapsed_ms: 11 });
    const error = Object.assign(new Error(`beichen.frontend_embed_info: ${code}`), { semantic: true, commandBindingValid: false });
    errors.push(error); throw error;
  } };
  assert.equal(await waitForOwnerFrontend(context, { now: () => clock, pause: async (ms) => { clock += ms; }, timeoutMs: 2000 }), ready);
  assert.equal(calls, 3); assert.equal(clock, 2000); assert.equal(report.commands.length, 2);
  assert.ok(errors.every((error) => error.commandBindingValid === false));
});

test("frontend readiness rejects missing, mismatched, late, timed-out or non-causal unbound journal evidence", async () => {
  for (const code of ["beichen.not_ready", "beichen.operation_busy"]) for (const change of [
    (report, row) => { report.commands.pop(); }, (report, row) => { report.commands.push({ ...row }); },
    (report, row) => { row.command = "identity.auth_status"; }, (report, row) => { row.code = "beichen.other_error"; },
    (report, row) => { row.outcome = "unknown"; }, (report, row) => { row.stage = "timed_out_unknown"; },
    (report, row) => { row.stage = "completed"; }, (report, row) => { row.late_result = {}; },
    (report, row) => { row.late_result = null; }, (report, row) => { row.timed_out = true; },
    (report, row) => { row.timeout = true; }, (report, row) => { report.commands = [...report.commands]; },
    (report, row, error) => { error.semantic = false; }, (report, row, error) => { error.message = "beichen.frontend_embed_info: other_error"; },
    (report, row, error) => { delete error.commandBindingValid; },
  ]) {
    const report = { commands: [] };
    const error = Object.assign(new Error(`beichen.frontend_embed_info: ${code}`), { semantic: true, commandBindingValid: false });
    let calls = 0;
    const context = { report, call: async () => {
      calls++;
      const row = { command: "beichen.frontend_embed_info", outcome: "rejected", stage: "submitted", code };
      report.commands.push(row); change(report, row, error); throw error;
    } };
    await assert.rejects(waitForOwnerFrontend(context), (received) => received === error);
    assert.equal(calls, 1);
  }
  const completedBusy = Object.assign(new Error("beichen.frontend_embed_info: beichen.operation_busy"), { semantic: true, commandBindingValid: true });
  await assert.rejects(waitForOwnerFrontend({ call: async () => { throw completedBusy; } }), (error) => error === completedBusy);
  const old = { command: "beichen.frontend_embed_info", outcome: "rejected", stage: "submitted", code: "beichen.not_ready" };
  await assert.rejects(waitForOwnerFrontend({ report: { commands: [old] }, call: async () => {
    throw Object.assign(new Error("beichen.frontend_embed_info: beichen.not_ready"), { semantic: true, commandBindingValid: false });
  } }), /beichen\.not_ready/);
});

test("frontend readiness bounds the original direct-rejection wait without altering the raw journal", async () => {
  let clock = 0, calls = 0;
  const report = { commands: [] };
  await assert.rejects(waitForOwnerFrontend({ report, call: async () => {
    const code = calls % 2 === 0 ? "beichen.operation_busy" : "beichen.not_ready";
    calls++; report.commands.push({ command: "beichen.frontend_embed_info", outcome: "rejected", stage: "submitted", code });
    throw Object.assign(new Error(`beichen.frontend_embed_info: ${code}`), { semantic: true, commandBindingValid: false });
  } }, { now: () => clock, pause: async (ms) => { clock += ms; }, timeoutMs: 1000 }), /frontend_readiness_timeout/);
  assert.equal(calls, 2); assert.equal(clock, 1000);
  assert.ok(report.commands.every((row) => row.outcome === "rejected" && row.stage === "submitted"));
});

test("Workbench seed barrier waits only for causal pre-admission not-ready and precedes every owner business write", async () => {
  const report = { commands: [] }, raw = { schema_version: "2.0", catalog_revision: 1, catalog_sha256: "a".repeat(64), channels: [] };
  let clock = 0, calls = 0;
  const context = { report, call: async (...args) => {
    assert.deepEqual(args, ["llm_workbench_provider_management_snapshot", "llm.management.providers.snapshot", {}]);
    if (++calls === 3) return raw;
    report.commands.push({ command: "llm.management.providers.snapshot", code: "llm.workbench.not_ready", outcome: "rejected", stage: "submitted" });
    throw Object.assign(new Error("llm.management.providers.snapshot: llm.workbench.not_ready"), { semantic: true, commandBindingValid: false });
  } };
  const result = await waitForOwnerWorkbench(context, { now: () => clock, pause: async (ms) => { clock += ms; }, timeoutMs: 2000 });
  assert.equal(result.catalog_revision, 1); assert.deepEqual(result.channels, {});
  assert.equal(calls, 3); assert.equal(clock, 2000);
  assert.ok(report.commands.every((row) => row.outcome === "rejected" && row.stage === "submitted"));
  const code = beforeUpgrade.toString(), barrier = code.indexOf("await waitForOwnerWorkbench(context)");
  assert.ok(barrier >= 0 && barrier < code.indexOf('await ports.front("/api/llm/channels", {'));
  assert.ok(barrier < code.indexOf('await ports.front("/api/settings", {'));
});

test("Workbench upgrade readback barrier precedes the direct saved-owner snapshot and any new conversation", () => {
  const code = afterUpgrade.toString(), barrier = code.indexOf("await waitForOwnerWorkbench(context)");
  assert.ok(barrier > code.indexOf("assert.deepEqual(inventory, state.inventory)"));
  assert.ok(barrier < code.indexOf("await readSavedOwnerConfiguration(context, ports)"));
  assert.ok(barrier < code.indexOf('await conversation(ports, state.model, "readback"'));
});

test("Workbench barrier waits for causal runtime-unavailable without treating it as a snapshot", async () => {
  const report = { commands: [] }, raw = { schema_version: "2.0", catalog_revision: 7, catalog_sha256: "b".repeat(64), channels: [] };
  const errors = [], pauses = [];
  let clock = 0, calls = 0;
  const context = { report, call: async (...args) => {
    assert.deepEqual(args, ["llm_workbench_provider_management_snapshot", "llm.management.providers.snapshot", {}]);
    if (++calls === 3) return raw;
    const code = calls === 1 ? "llm.workbench.runtime_unavailable" : "llm.workbench.not_ready";
    report.commands.push({ command: "llm.management.providers.snapshot", code, outcome: "rejected", stage: "submitted" });
    const error = Object.assign(new Error(`llm.management.providers.snapshot: ${code}`), { semantic: true, commandBindingValid: false });
    errors.push(error); throw error;
  } };
  const result = await waitForOwnerWorkbench(context, { now: () => clock, timeoutMs: 2000, pause: async ms => {
    assert.equal(calls, pauses.length + 1); pauses.push(ms); clock += ms;
  } });
  assert.equal(result.catalog_revision, 7); assert.deepEqual(result.channels, {});
  assert.equal(calls, 3); assert.deepEqual(pauses, [1000, 1000]);
  assert.deepEqual(report.commands.map(row => row.code), ["llm.workbench.runtime_unavailable", "llm.workbench.not_ready"]);
  assert.ok(errors.every(error => error.commandBindingValid === false));
});

test("Workbench barrier never retries busy, unknown, unbound, stale, late, completed or mismatched evidence", async () => {
  for (const code of ["llm.workbench.not_ready", "llm.workbench.runtime_unavailable"]) for (const change of [
    (report, row) => { report.commands.pop(); }, (report, row) => { report.commands.push({ ...row }); },
    (report, row) => { report.commands = [...report.commands]; },
    (report, row) => { row.command = "llm.management.providers.apply"; },
    (report, row) => { row.code = code === "llm.workbench.not_ready" ? "llm.workbench.runtime_unavailable" : "llm.workbench.not_ready"; },
    (report, row) => { row.stage = "completed"; }, (report, row) => { row.outcome = "unknown"; },
    (report, row) => { row.late_result = {}; }, (report, row) => { row.timed_out = true; },
    (report, row) => { row.timeout = true; }, (report, row, error) => { error.semantic = false; },
    (report, row, error) => { error.commandBindingValid = true; },
    (report, row, error) => { delete error.commandBindingValid; },
    (report, row, error) => { error.message = "llm.management.providers.snapshot: llm.workbench.busy"; row.code = "llm.workbench.busy"; },
  ]) {
    const report = { commands: [] }, error = Object.assign(new Error(`llm.management.providers.snapshot: ${code}`),
      { semantic: true, commandBindingValid: false });
    let calls = 0;
    const context = { report, call: async () => {
      calls++;
      const row = { command: "llm.management.providers.snapshot", code, outcome: "rejected", stage: "submitted" };
      report.commands.push(row); change(report, row, error); throw error;
    } };
    await assert.rejects(waitForOwnerWorkbench(context), (received) => received === error); assert.equal(calls, 1);
  }
});

test("Workbench barrier stops runtime-unavailable at the original ninety-second bound", async () => {
  const report = { commands: [] }, pauses = [];
  let clock = 0, calls = 0;
  await assert.rejects(waitForOwnerWorkbench({ report, call: async (...args) => {
    assert.deepEqual(args, ["llm_workbench_provider_management_snapshot", "llm.management.providers.snapshot", {}]);
    calls++;
    report.commands.push({ command: "llm.management.providers.snapshot", code: "llm.workbench.runtime_unavailable", outcome: "rejected", stage: "submitted" });
    throw Object.assign(new Error("llm.management.providers.snapshot: llm.workbench.runtime_unavailable"), { semantic: true, commandBindingValid: false });
  } }, { now: () => clock, pause: async ms => { pauses.push(ms); clock += ms; } }), /workbench_readiness_timeout/);
  assert.equal(clock, 90_000); assert.equal(calls, 91); assert.equal(report.commands.length, 91);
  assert.equal(pauses.length, 90); assert.ok(pauses.every(ms => ms === 1000));
  assert.ok(report.commands.every(row => row.code === "llm.workbench.runtime_unavailable" && row.outcome === "rejected"));
});

test("Workbench barrier never waits on explicit fatal, authentication, owner or cancellation failures", async () => {
  for (const code of ["llm.workbench.startup_failed", "llm.workbench.health_failed", "llm.workbench.authentication_failed",
    "llm.workbench.identity_changed", "llm.workbench.request_cancelled", "identity.authentication_required"]) {
    const report = { commands: [] }, error = Object.assign(new Error(`llm.management.providers.snapshot: ${code}`),
      { semantic: true, commandBindingValid: false });
    let calls = 0, pauses = 0;
    await assert.rejects(waitForOwnerWorkbench({ report, call: async () => {
      calls++; report.commands.push({ command: "llm.management.providers.snapshot", code, outcome: "rejected", stage: "submitted" }); throw error;
    } }, { pause: async () => { pauses++; } }), received => received === error);
    assert.equal(calls, 1); assert.equal(pauses, 0);
  }
});

test("Workbench barrier keeps its ninety-second bound and rejects a malformed successful snapshot before seeding", async () => {
  let clock = 0, calls = 0;
  const report = { commands: [] };
  await assert.rejects(waitForOwnerWorkbench({ report, call: async () => {
    calls++; report.commands.push({ command: "llm.management.providers.snapshot", code: "llm.workbench.not_ready", outcome: "rejected", stage: "submitted" });
    throw Object.assign(new Error("llm.management.providers.snapshot: llm.workbench.not_ready"), { semantic: true, commandBindingValid: false });
  } }, { now: () => clock, pause: async (ms) => { clock += ms; }, timeoutMs: 1000 }), /workbench_readiness_timeout/);
  assert.equal(calls, 2); assert.equal(clock, 1000);
  await assert.rejects(waitForOwnerWorkbench({ call: async () => { throw new Error("not called"); } }, { timeoutMs: 90001 }), /bound_invalid/);
  let malformed = 0;
  await assert.rejects(waitForOwnerWorkbench({ call: async () => { malformed++; return {}; } }), /saved_workbench_snapshot_invalid/);
  assert.equal(malformed, 1);
});

const m00Owner = Object.freeze({ person_id: "a".repeat(64), device_id: "b".repeat(32), personal_workspace_id: "c".repeat(32) });
const m00Auth = Object.freeze({ ...m00Owner, phase: "authenticated", session_kind: "formal_device" });
const m00Frontend = Object.freeze({ url: "http://127.0.0.1:1234/" });
const m00Catalog = Object.freeze({ schema_version: "2.0", catalog_revision: 7, catalog_sha256: "d".repeat(64), channels: [] });
const m00ReadArguments = new Map([
  ["beichen.frontend_embed_info", ["beichen_frontend_embed_info", { force: false }]],
  ["llm.management.providers.snapshot", ["llm_workbench_provider_management_snapshot", {}]],
  ["identity.auth_status", ["identity_auth_status", {}]],
]);

function m00InitializationFixture(reply) {
  let clock = 0, active = 0;
  const calls = [], delays = [], report = { commands: [] };
  const options = { now: () => clock, pause: async ms => { assert.equal(active, 0); delays.push(ms); clock += ms; } };
  const context = { report, m00InitializationOwner: m00Owner, call: async (name, command, payload, nativeOptions) => {
    assert.ok(m00ReadArguments.has(command), `unexpected business dispatch: ${command}`);
    assert.deepEqual([name, payload], m00ReadArguments.get(command));
    assert.equal(active++, 0, "only one native read may be pending");
    const call = { command, at: clock, timeoutMs: nativeOptions?.timeoutMs };
    assert.deepEqual(Object.keys(nativeOptions), ["timeoutMs"]);
    assert.ok(Number.isInteger(call.timeoutMs) && call.timeoutMs > 0 && call.timeoutMs <= 10_000);
    calls.push(call);
    const reject = (code, { bound = false, semantic = true, journal = {} } = {}) => {
      report.commands.push({ command, code, outcome: bound ? "failed" : "rejected", stage: bound ? "completed" : "submitted", ...journal });
      throw Object.assign(new Error(`${command}: ${code}`), { semantic, commandBindingValid: bound });
    };
    try { return await reply({ ...call, reject, advance: ms => { clock += ms; } }); }
    finally { active--; }
  } };
  return { calls, delays, report, options, context };
}

test("M00 initialization admits typed readiness after ninety seconds with serial bounded reads", async () => {
  let frontendReads = 0;
  const fixture = m00InitializationFixture(({ command, at, reject }) => {
    if (command === "beichen.frontend_embed_info") {
      if (++frontendReads === 1) return reject("beichen.operation_busy");
      if (frontendReads === 2) return reject("beichen.not_ready", { bound: true });
      if (frontendReads === 3) return reject("beichen.not_ready");
      return m00Frontend;
    }
    if (command === "llm.management.providers.snapshot") {
      if (at < 100_000) return reject(at < 30_000 ? "llm.workbench.runtime_unavailable" : "llm.workbench.not_ready");
      return m00Catalog;
    }
    return m00Auth;
  });
  const result = await observeUpgradeOwnerInitialization(fixture.context, "before_upgrade", fixture.options);
  assert.equal(result.frontend, m00Frontend);
  assert.equal(result.workbench.catalog_revision, 7);
  assert.deepEqual(result.workbench.channels, {});
  assert.deepEqual(fixture.delays.slice(0, 7), [2000, 4000, 8000, 2000, 4000, 8000, 8000]);
  assert.ok(fixture.calls.every(({ timeoutMs }) => timeoutMs === 10_000));
  assert.equal(fixture.calls.at(-1).command, "identity.auth_status");
  const observation = fixture.report.owner_initialization.before_upgrade;
  assert.equal(observation.status, "ready");
  assert.ok(observation.elapsed_ms > 90_000 && observation.elapsed_ms < 600_000);
  assert.equal(observation.product_startup_deadline, false);
  const before = fixture.calls.length;
  await assert.rejects(observeUpgradeOwnerInitialization(fixture.context, "before_upgrade", fixture.options), /initialization_observation_already_attempted/);
  assert.equal(fixture.calls.length, before);
  await observeUpgradeOwnerInitialization(fixture.context, "after_upgrade", fixture.options);
  assert.equal(fixture.report.owner_initialization.after_upgrade.status, "ready");
  assert.equal(fixture.report.owner_initialization.after_upgrade.budget_ms, 600_000);
});

test("M00 initialization shares the remaining 600-second window and records exhaustion as unsettled", async () => {
  const fixture = m00InitializationFixture(({ command, at, reject }) => {
    if (command === "beichen.frontend_embed_info") return at < 590_000 ? reject("beichen.operation_busy") : m00Frontend;
    assert.equal(command, "llm.management.providers.snapshot");
    return reject("llm.workbench.not_ready");
  });
  await assert.rejects(observeUpgradeOwnerInitialization(fixture.context, "before_upgrade", fixture.options), /initialization_observation_unsettled/);
  assert.deepEqual(fixture.calls.filter(row => row.command === "llm.management.providers.snapshot")
    .map(({ at, timeoutMs }) => [at, timeoutMs]), [[590_000, 10_000], [592_000, 8000], [596_000, 4000]]);
  assert.ok(fixture.calls.every(({ at, timeoutMs }) => at < 600_000 && timeoutMs <= 600_000 - at));
  assert.deepEqual(fixture.delays.slice(-3), [2000, 4000, 4000]);
  const observation = fixture.report.owner_initialization.before_upgrade;
  assert.equal(observation.status, "unsettled");
  assert.equal(observation.step, "workbench");
  assert.equal(observation.elapsed_ms, 600_000);
  assert.equal(observation.read_attempts.identity, 0);
});

test("M00 initialization never retries a timeout, unknown, changed identity or unsupported rejection", async () => {
  for (const [code, fields] of [
    ["test.native_outcome_unknown", { semantic: false, journal: { outcome: "unknown", stage: "timed_out_unknown" } }],
    ["llm.workbench.identity_changed", {}],
    ["llm.workbench.busy", {}],
    ["llm.workbench.startup_failed", {}],
    ["llm.workbench.not_ready", { journal: { late_result: { status: "rejected" } } }],
    ["llm.workbench.runtime_unavailable", { bound: true }],
  ]) {
    const fixture = m00InitializationFixture(({ command, reject }) => command === "beichen.frontend_embed_info" ? m00Frontend : reject(code, fields));
    await assert.rejects(observeUpgradeOwnerInitialization(fixture.context, "before_upgrade", fixture.options), error =>
      error.message === `llm.management.providers.snapshot: ${code}`);
    assert.equal(fixture.calls.length, 2);
    assert.deepEqual(fixture.delays, []);
    assert.equal(fixture.report.owner_initialization.before_upgrade.status, "stopped_no_retry");
  }
  for (const field of ["person_id", "device_id", "personal_workspace_id", "phase"]) {
    const fixture = m00InitializationFixture(({ command }) => command === "beichen.frontend_embed_info" ? m00Frontend
      : command === "llm.management.providers.snapshot" ? m00Catalog : { ...m00Auth, [field]: "changed" });
    await assert.rejects(observeUpgradeOwnerInitialization(fixture.context, "after_upgrade", fixture.options), /native_owner_identity_mismatch/);
    assert.deepEqual(fixture.calls.map(row => row.command), [...m00ReadArguments.keys()]);
    assert.deepEqual(fixture.delays, []);
  }
});

test("M00 initialization cannot accept a process-health DTO or late catalog as readiness", async () => {
  const healthOnly = m00InitializationFixture(({ command }) => command === "beichen.frontend_embed_info" ? m00Frontend : { phase: "Running", health: "Healthy" });
  await assert.rejects(observeUpgradeOwnerInitialization(healthOnly.context, "before_upgrade", healthOnly.options), /saved_workbench_snapshot_invalid/);
  assert.equal(healthOnly.calls.length, 2);
  assert.deepEqual(healthOnly.delays, []);

  const late = m00InitializationFixture(({ command, at, reject, advance }) => {
    if (command === "beichen.frontend_embed_info") return at < 590_000 ? reject("beichen.not_ready") : m00Frontend;
    advance(10_000);
    return m00Catalog;
  });
  await assert.rejects(observeUpgradeOwnerInitialization(late.context, "after_upgrade", late.options), /initialization_observation_unsettled/);
  assert.equal(late.calls.at(-1).command, "llm.management.providers.snapshot");
  assert.equal(late.calls.filter(row => row.command === "llm.management.providers.snapshot").length, 1);
});

test("M00 initialization is wired before owner writes and forwards the native observation option", async () => {
  const before = beforeUpgrade.toString(), after = afterUpgrade.toString();
  const beforeGate = before.indexOf('await observeUpgradeOwnerInitialization(context, "before_upgrade")');
  const afterGate = after.indexOf('await observeUpgradeOwnerInitialization(context, "after_upgrade")');
  assert.ok(beforeGate >= 0 && beforeGate < before.indexOf('await ports.front("/api/llm/channels", {'));
  assert.ok(beforeGate < before.indexOf('await ports.front("/api/settings", {'));
  assert.ok(afterGate >= 0 && afterGate < after.indexOf('await conversation(ports, state.model, "readback"'));
  assert.ok(before.includes("observedFrontend: initialization?.frontend") && after.includes("observedFrontend: initialization?.frontend"));
  const caller = await readFile(new URL("../release/verify-internal-release-update.mjs", import.meta.url), "utf8");
  assert.match(caller, /context\.call = async \(name, command, payload, options\)/);
  assert.match(caller, /context\.native\.invoke\(context\.peer, name, command, payload, options\)/);
  assert.match(caller, /m00InitializationOwner: context\.report\.kind === "internal_release_same_schema_update"/);
});

const sample = specimen("123456789abcdef012345678");
const names = ["beichen_list_capabilities", "beichen_describe_capability", "beichen_sequence_create_protocol",
  "beichen_sequence_validate_protocol", "beichen_sequence_register_protocol",
  "beichen_sequence_run_protocol", "xsy_active_note_set", "xsy_active_note_read", "xingshi_query", "xingshi_get_record"];
const tool = (name) => ({ type: "function", function: { name, parameters: { type: "object" } } });
const tools = names.filter((name) => !name.startsWith("beichen_sequence_")).map(tool);
const capabilityIds = { beichen_sequence_create_protocol: "beichen.sequence.create_protocol",
  beichen_sequence_validate_protocol: "beichen.sequence.validate_protocol", beichen_sequence_register_protocol: "beichen.sequence.register_protocol",
  xsy_active_note_set: "xsy.notebook.active_note_set", xsy_active_note_read: "xsy.notebook.active_note_read",
  xingshi_query: "beichen.xingshi.query_business", xingshi_get_record: "beichen.xingshi.get_business" };
const modified = "2026-10-26T12:00:00Z";
const recordId = "synthetic-memory-owned-by-original-runtime";
const note = () => ({ fields: [{ field_key: "temporary_memo", content: sample.note, modified_at: modified }] });
const execution = (id) => ({ status: "completed", protocol_id: sample.definition.protocol_id,
  protocol_version: "1.0.0", protocol_invocation_id: id,
  steps: [{ title: "Read active note", status: "completed", output: note() }],
  output: { value: "SYNTHETIC_OWNER_METHOD_EXECUTED" } });
const bodyFor = (phase, value = sample) => ({ model: MODEL, tools: structuredClone(tools), messages: [{ role: "user",
  content: `${phase === "seed" ? value.source_query : `${value.marker} INTERNAL_OWNER_PHASE=readback`}\nSynthetic local acceptance.` }] });
const envelope = (output) => ({ result: { status: "succeeded", output,
  effect_receipt: { owner_id: "synthetic_original_owner", receipt_id: "synthetic_fixture_receipt" } } });

function fixtureOutput(item) {
  if (item.function?.name === "beichen_describe_capability") {
    const args = JSON.parse(item.function.arguments);
    if (args.target_kind === "ability_protocol") return { target_kind: "ability_protocol", target_id: sample.definition.protocol_id,
      definition: { ...structuredClone(sample.definition), content_pin: { ref_id: sample.definition.protocol_id,
        version: "1.0.0", definition_hash: "b".repeat(64) } } };
    return { target_kind: "tool", target_id: capabilityIds[args.name],
      definition: { capability_id: capabilityIds[args.name], llm_name: args.name, exposure_mode: "discoverable",
        input_schema: { type: "object", properties: {}, additionalProperties: false } },
      content_pin: { ref_id: capabilityIds[args.name], definition_hash: "d".repeat(64) } };
  }
  switch (item.id) {
    case "seed-create": return { candidate_id: "synthetic__internal_owner", protocol_id: sample.definition.protocol_id,
      version: "1.0.0", state: "candidate", registered: false, carried_materials_complete: true,
      manifest_hash: "a".repeat(64) };
    case "seed-note": return { field_key: "temporary_memo", modified_at: modified };
    case "seed-validate": return { valid: true };
    case "seed-note-read": case "readback-note": return note();
    case "seed-register": return { protocol_id: sample.definition.protocol_id, version: "1.0.0", revision: 1,
      registration_id: "synthetic_registration", definition_hash: "b".repeat(64), catalog_loaded: true };
    case "seed-run": return execution("synthetic_before_invocation");
    case "readback-run": return execution("synthetic_after_invocation");
    case "readback-query": return { records: [{ record_id: recordId, read_dataset: "formal_memory", modified_at: modified }] };
    case "readback-memory": return { record_id: recordId, modified_at: modified, content: sample.source_query,
      byte_offset: 0, next_offset: null };
    default: return { synthetic_fixture: true };
  }
}

function appendReply(body, reply, output = fixtureOutput) {
  body.messages.push(reply.choices[0].message);
  for (const item of reply.choices[0].message.tool_calls ?? []) {
    body.messages.push({ role: "tool", tool_call_id: item.id, content: JSON.stringify(envelope(output(item))) });
    if (item.function.name === "beichen_describe_capability") {
      const args = JSON.parse(item.function.arguments), name = args.target_kind === "ability_protocol" ? "beichen_sequence_run_protocol" : args.name;
      if (!body.tools.some((entry) => entry.function.name === name)) body.tools.push(tool(name));
    }
  }
}

function runPhase(model, phase, output = fixtureOutput) {
  const body = bodyFor(phase, model.sample); const replies = [];
  for (let step = 0; step < 10; step++) {
    const reply = model.response(body); replies.push(reply);
    if (!reply.choices[0].message.tool_calls) return replies;
    appendReply(body, reply, output);
  }
  assert.fail("Synthetic provider did not finish its fixed bounded method");
}

test("fixed seed and readback use progressive original owners and preserve exact version guards", () => {
  const requestId = ownerConversationRequestId("seed"), value = structuredClone(sample);
  value.source_query += ` REQUEST_ID=${requestId}`;
  const model = new OwnerModel(value);
  const output = (item) => { const result = fixtureOutput(item); if (item.id === "readback-memory") result.content = value.source_query; return result; };
  const seed = runPhase(model, "seed", output);
  assert.equal(seed.length, 8);
  assert.deepEqual(seed[0].choices[0].message.tool_calls.map((item) => JSON.parse(item.function.arguments).query), ["sequence", "notebook"]);
  assert.equal(seed[1].choices[0].message.tool_calls.length, 5);
  assert.ok(!seed[1].choices[0].message.tool_calls.some((item) => /sequence_(?:list|run)_protocol/.test(JSON.parse(item.function.arguments).name)));
  assert.deepEqual(JSON.parse(seed[2].choices[0].message.tool_calls[0].function.arguments), { definition: model.sample.definition });
  assert.deepEqual(model.sample.definition.nodes[0].metadata.owner_binding,
    { kind: "tool", ref_id: "xsy.notebook.active_note_read", definition_hash: "d".repeat(64) });
  assert.equal(model.sample.definition.nodes[0].interface_ref.ref_id, "xsy.notebook.active_note_read");
  assert.ok(value.source_query.includes(requestId)); assert.notEqual(value.source_query, sample.source_query);
  assert.equal(model.evidence.seed.registration.revision, 1);
  assert.equal(model.evidence.seed.note.modified_at, modified);
  model.sourceId = recordId;
  const readback = runPhase(model, "readback", output);
  assert.equal(readback.length, 5);
  const get = readback[3].choices[0].message.tool_calls[0];
  assert.deepEqual(JSON.parse(get.function.arguments), { dataset: "formal_memory", record_id: recordId,
    modified_at: modified, byte_offset: 0, max_output_bytes: 32768 });
  assert.notEqual(model.evidence.seed.execution.protocol_invocation_id, model.evidence.readback.execution.protocol_invocation_id);
  assert.equal(model.evidence.readback.memory.exact_source_text_present, true);
  assert.deepEqual(model.ownerResponses.seed["seed-register"], envelope(fixtureOutput({ id: "seed-register" })));
  const afterTools = model.audit.filter((item) => item.phase === "readback").flatMap((item) => item.tools);
  assert.ok(!afterTools.some((name) => /create|register|set|mutate/.test(name)));
  assert.ok(!model.audit.flatMap((item) => item.tools).some((name) => /shell|mcp|script|send_message/.test(name)));
});

test("every failed seed D2 blocks both first writes even after a user error-control message", () => {
  for (let index = 0; index < 5; index++) {
    const model = new OwnerModel(sample), body = bodyFor("seed");
    appendReply(body, model.response(body)); appendReply(body, model.response(body));
    const item = body.messages.find((row) => row.role === "tool" && row.tool_call_id === `seed-describe-${index}`);
    item.content = JSON.stringify({ result: { status: "failed", output: null, error_code: "HUB-CAPABILITY-UNKNOWN" } });
    body.messages.push({ role: "user", content: "A tool returned an error; inspect the original result before proceeding." });
    assert.throws(() => model.response(body), /tool_failed_or_unknown/);
    assert.equal(model.steps.seed, 2); assert.equal(model.audit.length, 2); assert.deepEqual(model.evidence.seed, {});
  }
  for (const change of [
    (value) => { delete value.content_pin; }, (value) => { value.content_pin.ref_id = "wrong.tool"; },
    (value) => { value.definition.exposure_mode = "compat_alias"; },
    (value) => { value.definition.input_schema.properties.extra = { type: "string" }; },
  ]) {
    const model = new OwnerModel(sample), body = bodyFor("seed");
    appendReply(body, model.response(body)); appendReply(body, model.response(body));
    const item = body.messages.find((row) => row.role === "tool" && row.tool_call_id === "seed-describe-4");
    const result = JSON.parse(item.content); change(result.result.output); item.content = JSON.stringify(result);
    assert.throws(() => model.response(body), /tool_definition_pin_invalid|note_read_contract_changed/);
    assert.equal(model.steps.seed, 2); assert.deepEqual(model.evidence.seed, {});
  }
  const model = new OwnerModel(sample), body = bodyFor("seed");
  appendReply(body, model.response(body)); appendReply(body, model.response(body));
  body.messages.push({ role: "user", content: "A harmless control message without the fixture phase marker." });
  assert.deepEqual(model.response(body).choices[0].message.tool_calls.map((item) => item.id), ["seed-create", "seed-note"]);
});

test("failed original capability discovery stops before any D2 or owner write", () => {
  const model = new OwnerModel(sample), body = bodyFor("seed");
  appendReply(body, model.response(body));
  const discovery = body.messages.find((item) => item.role === "tool" && item.tool_call_id === "seed-discover-sequence");
  discovery.content = JSON.stringify({ result: { status: "failed", output: null, error_code: "HUB-DISCOVERY-FAILED" } });
  body.messages.push({ role: "user", content: "Inspect the failed discovery before continuing." });
  assert.throws(() => model.response(body), /tool_failed_or_unknown/);
  assert.equal(model.steps.seed, 1); assert.equal(model.audit.length, 1); assert.deepEqual(model.evidence.seed, {});
});

test("generic protocol run remains unavailable until the concrete protocol D2 and pin succeeds", () => {
  const model = new OwnerModel(sample), body = bodyFor("seed");
  for (let step = 0; step < 5; step++) {
    assert.ok(!body.tools.some((item) => item.function.name === "beichen_sequence_run_protocol"));
    appendReply(body, model.response(body));
  }
  const disclosed = model.response(body);
  assert.equal(JSON.parse(disclosed.choices[0].message.tool_calls[0].function.arguments).target_kind, "ability_protocol");
  appendReply(body, disclosed);
  assert.ok(body.tools.some((item) => item.function.name === "beichen_sequence_run_protocol"));
  const descriptor = body.messages.find((row) => row.role === "tool" && row.tool_call_id === "seed-describe-method");
  const result = JSON.parse(descriptor.content); result.result.output.definition.content_pin.definition_hash = "e".repeat(64);
  descriptor.content = JSON.stringify(result);
  assert.throws(() => model.response(body), /protocol_definition_pin_invalid/);
});

test("missing disclosure and unknown scope fail closed without fallback or new attempts", () => {
  assert.throws(() => specimen("../bad"), /nonce_invalid/);
  const model = new OwnerModel(sample);
  const body = bodyFor("seed"); body.tools = [];
  assert.throws(() => model.response(body), /tool_not_disclosed/);
  assert.equal(model.failed, true); assert.equal(model.steps.seed, 0);
  assert.throws(() => model.response(bodyFor("seed")), /provider_scope_invalid/);
  assert.equal(model.audit.length, 0);
  const unscoped = new OwnerModel(sample);
  const unknown = bodyFor("seed"); unknown.messages[0].content = "Unrelated user input";
  assert.throws(() => unscoped.response(unknown), /provider_phase_invalid/);
  const wrapped = new OwnerModel(sample); const original = bodyFor("seed");
  original.messages[0].content = `[Current authenticated input]\n${original.messages[0].content}\n[End input]`;
  assert.equal(wrapped.response(original).choices[0].finish_reason, "tool_calls");
});

test("a failed or ambiguous tool response cannot be promoted to owner success", () => {
  const body = bodyFor("seed");
  body.messages.push({ role: "tool", tool_call_id: "seed-create", content: JSON.stringify({ result: { status: "failed", output: {} } }) });
  assert.throws(() => toolOutput(body, "seed-create"), /tool_failed_or_unknown/);
  body.messages.push(cloneLast(body));
  assert.throws(() => toolOutput(body, "seed-create"), /original_tool_result_missing/);
});

function cloneLast(body) { return structuredClone(body.messages.at(-1)); }

test("readback rejects changed note, stale source guard, repeated invocation and partial memory", () => {
  for (const mode of ["note", "source", "invocation", "partial", "method_note"]) {
    const model = new OwnerModel(sample); runPhase(model, "seed"); model.sourceId = recordId;
    const changed = (item) => {
      const output = fixtureOutput(item);
      if (mode === "note" && item.id === "readback-note") output.fields[0].modified_at = "2026-10-27T00:00:00Z";
      if (mode === "source" && item.id === "readback-query") delete output.records[0].modified_at;
      if (mode === "invocation" && item.id === "readback-run") output.protocol_invocation_id = "synthetic_before_invocation";
      if (mode === "partial" && item.id === "readback-memory") output.next_offset = 42;
      if (mode === "method_note" && item.id === "readback-run") output.steps[0].output.fields[0].content = "changed";
      return output;
    };
    assert.throws(() => runPhase(model, "readback", changed), /note_changed_after_update|memory_read_guard_missing|protocol_invocation_replayed|full_memory_readback_missing_source|original_tool_note_changed/);
    assert.equal(model.failed, true);
  }
});

test("loopback provider implements ordinary OpenAI JSON and streaming responses, without real provider access", async () => {
  for (const stream of [false, true]) {
    const model = new OwnerModel(sample); const provider = await startProvider(model);
    try {
      assert.equal(new URL(provider.base_url).hostname, "127.0.0.1");
      const response = await fetch(`${provider.base_url}/chat/completions`, { method: "POST",
        headers: { "Content-Type": "application/json", Authorization: `Bearer ${provider.token}` },
        body: JSON.stringify({ ...bodyFor("seed"), stream }) });
      assert.equal(response.status, 200);
      if (stream) {
        const text = await response.text();
        assert.match(response.headers.get("content-type"), /text\/event-stream/);
        assert.match(text, /"tool_calls"/); assert.ok(text.endsWith("data: [DONE]\n\n"));
      } else {
        const reply = await response.json(); assert.equal(reply.model, MODEL);
        assert.equal(reply.choices[0].finish_reason, "tool_calls");
      }
      assert.equal(model.steps.seed, 1); assert.equal(model.audit.length, 1);
    } finally { await provider.close(); }
  }
});

test("provider refuses wrong auth/path and never dispatches a tool", async () => {
  const model = new OwnerModel(sample); const provider = await startProvider(model);
  try {
    const response = await fetch(`${provider.base_url}/chat/completions`, { method: "POST",
      headers: { "Content-Type": "application/json", Authorization: "Bearer wrong" }, body: JSON.stringify(bodyFor("seed")) });
    assert.equal(response.status, 409); assert.equal(model.audit.length, 0); assert.equal(model.failed, true);
  } finally { await provider.close(); }
});

test("closed fixture provider can rebind only its exact retained loopback endpoint and token", async () => {
  const original = await startProvider(new OwnerModel(sample)); await original.close();
  const model = new OwnerModel(sample), rebound = await startProvider(model, { reuse: original });
  try {
    assert.equal(rebound.base_url, original.base_url); assert.equal(rebound.token, original.token);
    const response = await fetch(`${rebound.base_url}/chat/completions`, { method: "POST", headers: { "Content-Type": "application/json",
      Authorization: `Bearer ${original.token}` }, body: JSON.stringify(bodyFor("seed")) });
    assert.equal(response.status, 200); assert.equal(model.steps.seed, 1);
    await assert.rejects(startProvider(new OwnerModel(sample), { reuse: original }), /EADDRINUSE/);
  } finally { await rebound.close(); }
  await assert.rejects(startProvider(new OwnerModel(sample), { reuse: { ...original, base_url: "http://192.0.2.1:12345/v1" } }), /reuse_binding_invalid/);
  await assert.rejects(startProvider(new OwnerModel(sample), { reuse: { ...original, token: "wrong" } }), /reuse_binding_invalid/);
});

async function verifierResourceFixture(t, provider) {
  const base = fileURLToPath(new URL("../../.validation/", import.meta.url));
  await mkdir(base, { recursive: true });
  assert.equal((await lstat(base)).isSymbolicLink(), false);
  const workspace = await mkdtemp(join(base, "verifier-provider-reliability-"));
  const identity = await lstat(workspace);
  t.after(async () => {
    assert.equal(dirname(workspace), base.replace(/[\\/]$/, ""));
    assert.match(basename(workspace), /^verifier-provider-reliability-[A-Za-z0-9]+$/);
    assert.equal(await realpath(workspace), workspace);
    const current = await lstat(workspace);
    assert.equal(current.isSymbolicLink(), false); assert.equal(current.ino, identity.ino); assert.equal(current.dev, identity.dev);
    await rm(workspace, { recursive: true });
  });
  const fixtureRoot = join(workspace, ".validation/fresh"), installation = join(fixtureRoot, "installed-baseline");
  const context = { identity: { person_id: "1".repeat(64), device_id: "2".repeat(32), account_name: "synthetic-provider-resource-fixture" },
    paths: { workspace, fixtureRoot, installation, data: join(installation, "data"), root: join(workspace, ".validation/update") },
    report: { status: "HOLD_failed_or_unknown_no_replay", failure: { code: "internal_update.cold_wait_not_proven" },
      owner_readback: { before: { status: "passed" } } },
    call: () => assert.fail("cleanup must not issue product/native commands"),
    native: { normalExit: () => assert.fail("cleanup must not exit the product"), startOwned: () => assert.fail("cleanup must not launch anything") } };
  const state = { provider, identity: structuredClone(context.identity), phase: "seed_completed", conversation: { acknowledged: true },
    nativeOwners: { phase: "seed_completed" }, savedConfigurationPhase: "seed_completed" };
  bindSeedForProgramUpdate(context, state);
  return { context, state };
}

test("verifier reliability closes its actual owned loopback listener and active HTTP socket without changing HOLD or replaying seed", async (t) => {
  const model = new OwnerModel(sample), provider = await startProvider(model);
  const close = provider.close;
  try {
    const { context, state } = await verifierResourceFixture(t, provider);
    const original = JSON.stringify(context.report), endpoint = new URL(provider.base_url);
    const socket = connect(Number(endpoint.port), "127.0.0.1");
    const connected = new Promise((done, reject) => { socket.once("connect", done); socket.once("error", reject); });
    const closed = new Promise((done) => socket.once("close", done));
    socket.on("error", () => {});
    await connected;
    const accepted = new Promise((done) => socket.once("data", (bytes) => { assert.match(bytes.toString(), /100 Continue/); done(); }));
    socket.write(`POST /v1/chat/completions HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer ${provider.token}\r\nContent-Length: 1024\r\nExpect: 100-continue\r\n\r\n{`);
    await accepted;
    provider.close = () => assert.fail("resource cleanup must use the owned server closure, not a replaced callback");
    const result = await closeOwnedVerificationResources(context);
    await closed;
    assert.equal(result.status, "closed"); assert.equal(result.providers.length, 1);
    assert.equal(result.providers[0].listening, false); assert.equal(socket.destroyed, true);
    assert.equal(result.product_lifecycle_actions, 0); assert.equal(result.replayed_business_actions, false);
    assert.equal(state.phase, "seed_completed"); assert.equal(JSON.stringify(context.report), original);
    assert.equal(model.audit.length, 0); assert.equal(model.steps.seed, 0);
    assert.ok(!JSON.stringify(result).includes(provider.token));
    assert.equal((await closeOwnedVerificationResources(context)).status, "closed");
  } finally { await close(); }
});

test("verifier reliability refuses an unowned provider or changed owner binding rather than calling an arbitrary cleanup callback", async (t) => {
  for (const mode of ["unowned-provider", "owner-changed"]) {
    const provider = await startProvider(new OwnerModel(sample));
    try {
      let arbitraryCalls = 0;
      const candidate = mode === "unowned-provider" ? { ...provider, close: () => { arbitraryCalls++; } } : provider;
      const { context } = await verifierResourceFixture(t, candidate);
      if (mode === "owner-changed") context.identity = { ...context.identity, person_id: "9".repeat(64) };
      const result = await closeOwnedVerificationResources(context);
      assert.equal(result.status, "refused_or_unknown"); assert.equal(arbitraryCalls, 0);
      assert.equal(context.report.status, "HOLD_failed_or_unknown_no_replay");
      assert.equal(context.report.failure.code, "internal_update.cold_wait_not_proven");
      assert.ok(!JSON.stringify(result).includes(provider.token));
    } finally { await provider.close(); }
  }
  assert.equal((await closeOwnedVerificationResources(undefined)).status, "not_bound");
});

test("new conversation requires the exact failed readonly discovery terminal, without clearing its old model", () => {
  const requestId = "conversation-internal-owner-seed-" + "a".repeat(24);
  const state = { phase: "held_no_replay", model: { failed: true, failureCode: "owner_readback.provider_phase_invalid",
    steps: { seed: 2, readback: 0 }, evidence: { seed: {}, readback: {} }, audit: [{ step: 0 }, { step: 1 }],
    conversationIntents: [{ stage: "accepted", request_id: requestId }] } };
  const observed = { terminal_pull: { data: { delivery: { delivery_id: requestId, updates: [{ kind: "failed" }] } } },
    diagnostics: { data: { run_status: "failed", lookup_status: "found", journal_mutations: [], tools: Array.from({ length: 9 }, (_unused, index) => ({
      attempt_ordinal: index + 1, tool_name: index < 2 ? "beichen_list_capabilities" : "beichen_describe_capability", replayed: false,
      result_status: index === 5 || index === 6 ? "failed" : "succeeded", error_code: index === 5 || index === 6 ? "HUB-CAPABILITY-UNKNOWN" : null })) } } };
  const before = structuredClone(state);
  assert.equal(validateReadonlyDiscoveryFailure(state, observed), requestId); assert.deepEqual(state, before);
  for (const change of [
    (s) => { s.model.steps.seed = 3; }, (s) => { s.model.evidence.seed.note = "written"; },
    (s, o) => { o.terminal_pull.data.delivery.updates[0].kind = "completed"; },
    (s, o) => { o.diagnostics.data.journal_mutations.push({ kind: "write" }); },
    (s, o) => { o.diagnostics.data.tools[0].tool_name = "xsy_active_note_set"; },
    (s, o) => { o.diagnostics.data.tools[1].result_status = "unknown"; },
    (s, o) => { o.diagnostics.data.tools[5].error_code = "OTHER"; },
  ]) { const s = structuredClone(state), o = structuredClone(observed); change(s, o); assert.throws(() => validateReadonlyDiscoveryFailure(s, o), /unproven/); }
});

test("candidate bytes are compared as a complete original owner tree, not only protocol.json", async () => {
  const root = await mkdtemp(join(tmpdir(), "yichen-owner-readback-"));
  try {
    for (const name of ["PROTOCOL.md", "protocol.json", "candidate_manifest.json", "portable_manifest.json"])
      await writeFile(join(root, name), `synthetic original ${name}\n`, { flag: "wx" });
    await mkdir(join(root, "materials")); await writeFile(join(root, "materials", "retained.txt"), "synthetic retained material\n");
    const baseline = await candidateInventory(root);
    assert.equal(baseline.length, 5); assert.ok(baseline.some((item) => item.path === "materials/retained.txt"));
    assert.deepEqual(await candidateInventory(root), baseline);
    await writeFile(join(root, "materials", "retained.txt"), "changed\n");
    assert.notDeepEqual(await candidateInventory(root), baseline);
    await rm(join(root, "portable_manifest.json"));
    await assert.rejects(candidateInventory(root), /candidate_materials_incomplete/);
  } finally { await cleanupOwnedRoot(root); }
});

test("the hook cannot attach to arbitrary existing Data or start an App lifecycle", async () => {
  let calls = 0;
  const workspace = resolveWorkspace();
  await assert.rejects(beforeUpgrade({ call: async () => { calls++; },
    identity: { person_id: "a".repeat(64), device_id: "b".repeat(32), account_name: "synthetic" },
    paths: { workspace, root: join(workspace, ".validation", "update"), fixtureRoot: join(workspace, ".validation", "fresh"),
      installation: join(workspace, ".validation", "fresh", "installed-baseline"), data: join(workspace, "real-user-data") } }),
  /fresh_fixture_data_scope_required/);
  assert.equal(calls, 0);
});

function resolveWorkspace() { return join(tmpdir(), "yichen-owned-workspace"); }

test("channel gate refuses every preexisting enabled route and permits only this exact loopback model", () => {
  assert.equal(assertOnlyLocalChannel({ channels: [] }).enabled_channel_count, 0);
  const remote = { channel_id: "external", enabled: true, base_url: "https://example.invalid/v1" };
  assert.throws(() => assertOnlyLocalChannel({ channels: [remote] }), /preexisting_enabled_model_channel_refused/);
  const expected = { channel_id: "internal_owner_test", base_url: "http://127.0.0.1:12345/v1" };
  const fixture = { ...expected, enabled: true, adapter: "openai", provider_id: "synthetic_internal_owner", auth_kind: "bearer",
    models: [{ model_id: MODEL, provider_model: MODEL }] };
  assert.equal(assertOnlyLocalChannel({ channels: [fixture, { ...remote, enabled: false }] }, expected).enabled_channel_count, 1);
  assert.throws(() => assertOnlyLocalChannel({ channels: [fixture, remote] }, expected), /nonfixture_enabled_model_channel_refused/);
  assert.throws(() => assertOnlyLocalChannel({ channels: [{ ...fixture, base_url: "https://example.invalid/v1" }] }, expected), /model_channel_not_exact_fixture/);
  assert.throws(() => assertOnlyLocalChannel({ channels: [{ ...fixture, channel_id: "another_local" }] }, expected), /model_channel_not_exact_fixture/);
  assert.throws(() => assertOnlyLocalChannel({ channels: [{ ...fixture, enabled: "true" }] }, expected), /model_channel_catalog_invalid/);
});

async function cleanupOwnedRoot(root) {
  const actual = await realpath(root);
  assert.equal(dirname(actual).toLowerCase(), (await realpath(tmpdir())).toLowerCase());
  assert.ok(basename(actual).startsWith("yichen-owner-") && !(await lstat(root)).isSymbolicLink());
  await rm(actual, { recursive: true, force: true });
}

async function nativeOwnerFixture(t) {
  const workspace = await mkdtemp(join(tmpdir(), "yichen-owner-native-"));
  t.after(() => cleanupOwnedRoot(workspace));
  const fixtureRoot = join(workspace, ".validation/fresh");
  const installation = join(fixtureRoot, "installed-baseline");
  const data = join(installation, "data");
  const root = join(workspace, ".validation/update");
  await mkdir(data, { recursive: true }); await mkdir(root);
  const owner = { person_id: "a".repeat(64), device_id: "b".repeat(32), workspace_id: "c".repeat(32) };
  const state = { pid: 41001, epoch: "normal-epoch-before", notebookStoreVersion: 2, notebookScopeOverrides: {},
    documents: new Map(), templates: new Map(), checkpoints: new Map(),
    operations: new Map(), files: new Map(), instances: [], status: null, runtimeRevision: 0,
    content: { snapshot: null, pending_patches: [] }, media: { schema_version: 1, revision: 0, playlists: [] }, calls: [] };
  const clone = (value) => structuredClone(value);
  const context = { identity: { person_id: owner.person_id, device_id: owner.device_id, account_name: "synthetic" },
    paths: { workspace, root, fixtureRoot, installation, data },
    native: { findOwnedProcess: async (executable) => ({ pid: state.pid, executable, creation_ticks_utc: String(state.pid * 100) }) },
    call: async (name, command, payload) => {
      state.calls.push({ name, command, payload: clone(payload) });
      if (command.startsWith("notebook.") && command !== "notebook.inspect") {
        assert.deepEqual(payload.scope_token, { owner_person_id: owner.person_id, workspace_id: owner.workspace_id, auth_epoch: state.epoch });
      }
      switch (command) {
        case "identity.auth_status": return { phase: "authenticated", session_kind: "formal_device", ...owner, personal_workspace_id: owner.workspace_id };
        case "desktop.version_maintenance": return { program_root: installation, installation_root: installation, data_root: data, release: { build_id: "d".repeat(64) } };
        case "notebook.inspect": return { store_version: state.notebookStoreVersion,
          scope_token: { owner_person_id: owner.person_id, workspace_id: owner.workspace_id, auth_epoch: state.epoch, ...state.notebookScopeOverrides } };
        case "notebook.commit": {
          assert.equal(payload.expected_revision, null);
          const document = { ...clone(payload.document), revision: 1, updatedAt: "2026-10-30T00:00:00.000Z" };
          const receipt = { operation_id: payload.operation_id, document_id: document.id, revision: 1, updated_at: document.updatedAt };
          const result = { document, receipt }; state.documents.set(document.id, document); state.operations.set(payload.operation_id, result); return clone(result);
        }
        case "notebook.get": return clone(state.documents.get(payload.document_id) ?? null);
        case "notebook.template_commit": {
          const result = { id: payload.template_id, revision: 1, template: clone(payload.template) };
          state.templates.set(result.id, result); state.operations.set(payload.operation_id, result); return clone(result);
        }
        case "notebook.templates_list": return clone([...state.templates.values()]);
        case "notebook.operation_get": return clone(state.operations.get(payload.operation_id) ?? null);
        case "notebook.checkpoint_put": {
          const result = { instance_id: payload.instance_id, draft_id: payload.draft_id, document_id: payload.document_id,
            revision: 1, base_revision: payload.base_revision, generation: payload.generation, document: clone(payload.document) };
          state.checkpoints.set(result.draft_id, result); return clone(result);
        }
        case "notebook.checkpoint_get": return clone([...state.checkpoints.values()].filter((row) => row.instance_id === payload.instance_id));
        case "multimedia.playlists.load": case "multimedia.playlists.save": {
          assert.equal(payload.expected_person_id, owner.person_id); assert.equal(payload.expected_workspace_id, owner.workspace_id);
          if (command.endsWith("save")) {
            assert.equal(payload.expected_revision, state.media.revision);
            state.media = { schema_version: 1, revision: state.media.revision + 1, playlists: clone(payload.playlists) };
          }
          return clone(state.media);
        }
        case "component.instance_list": return { instances: clone(state.instances) };
        case "component.catalog": return { catalog: { generation: 1, catalog_hash: "e".repeat(64) }, components: [{ component_id: "yichen.research_reader", enabled: true }] };
        case "component.instance_create": {
          const instance = { instance_id: "original-native-education-instance", component_id: payload.component_id,
            person_id: owner.person_id, workspace_id: owner.workspace_id };
          state.instances.push(instance); return { status: "created", instance: clone(instance) };
        }
        case "component.instance_status_get": case "component.instance_status_publish": {
          if (command.endsWith("publish")) { assert.equal(payload.expected_runtime_revision, state.runtimeRevision); state.status = clone(payload.status); state.runtimeRevision++; }
          return { instance: { contract_version: 1, owner_kind: "component", owner_id: "yichen.research_reader", instance_id: payload.instance_id,
            person_id: owner.person_id, workspace_id: owner.workspace_id, lifecycle: "active", revision: state.runtimeRevision }, status: clone(state.status) };
        }
        case "component.content_get": return clone(state.content);
        case "component.content_publish": {
          state.content = { snapshot: { contract_version: 1, component_id: payload.component_id, instance_id: payload.instance_id,
            revision: payload.expected_revision + 1, document: clone(payload.document) }, pending_patches: [] }; return clone(state.content);
        }
        case "component.user_data.read": return { bytes: clone(state.files.get(payload.relative_path) ?? null) };
        case "component.user_data.list": return { entries: [...state.files].filter(([path]) => path.startsWith(payload.relative_path + "/")
          && !path.slice(payload.relative_path.length + 1).includes("/")).map(([path, bytes]) => ({ name: path.slice(payload.relative_path.length + 1), kind: "file", size_bytes: bytes.length })) };
        case "component.user_data.atomic_replace": state.files.set(payload.relative_path, clone(payload.bytes)); return { applied: true };
        case "component.user_data.delete": state.files.delete(payload.relative_path); return { applied: true };
        default: throw new Error(`Unexpected native test command ${command}`);
      }
    } };
  return { context, state, owner, reopen: () => { state.pid++; state.epoch = "normal-epoch-after"; } };
}

test("new owners use production document/controller codecs and original native semantic ports, not M01 or bare file hashes", async (t) => {
  const f = await nativeOwnerFixture(t);
  const seeded = await seedNativePersistentOwners(f.context);
  assert.equal(seeded.evidence.status, "passed");
  assert.equal(seeded.evidence.notebook.store_version, 2);
  assert.equal(seeded.evidence.notebook.document.content.main[0].extension.exact_owner_payload.retained[1], "two");
  assert.equal(seeded.evidence.notebook.checkpoint.generation, 7);
  assert.equal(seeded.evidence.multimedia.native_snapshot.revision, 2);
  assert.equal(seeded.evidence.multimedia.media_entries_seeded, 1);
  const mediaEntry = seeded.evidence.multimedia.native_snapshot.playlists[0].entries[0];
  assert.equal(mediaEntry.ref.kind, "local");
  assert.equal(mediaEntry.ref.resourceId, "9007199254740991");
  assert.equal(mediaEntry.availability, "unavailable");
  assert.equal(seeded.evidence.multimedia.media_reference_reresolution_proven, false);
  assert.equal(seeded.evidence.education.validated_state.reading.session.bookmarks.length, 1);
  const intents = (await readFile(join(f.context.paths.root, "native-persistent-owner-intents.jsonl"), "utf8")).trim().split("\n").map(JSON.parse);
  assert.ok(intents.some((row) => row.command === "notebook.commit" && row.intent.operation_id === seeded.state.notebook.receipt.operation_id));
  assert.ok(!JSON.stringify(intents).includes(f.state.epoch), "auth epoch is not persisted as a credential");
  f.reopen();
  const before = f.state.calls.length;
  const after = await readNativePersistentOwners(f.context, seeded.state);
  assert.equal(after.notebook.store_version, 2);
  assert.deepEqual(after.multimedia.native_snapshot.playlists[0].entries, [mediaEntry]);
  assert.equal(after.education.instance_id, seeded.state.education.instance_id);
  assert.notEqual(after.identity.process.pid, seeded.state.owner.process.pid);
  assert.ok(f.state.calls.slice(before).every((call) => /auth_status|version_maintenance|inspect|\.get$|operation_get|templates_list|checkpoint_get|\.load$|instance_list|user_data.read/.test(call.command)), "readback did not create, save or repair anything");
  assert.equal(f.state.calls.filter((call) => call.command === "notebook.commit").length, 3);
  assert.equal(f.state.calls.filter((call) => call.command === "multimedia.playlists.save").length, 2);
  assert.equal(f.state.calls.filter((call) => call.command === "component.instance_create").length, 1);
});

function changeOfficeContent(record) {
  if (record.kind === "workbook") {
    record.nativeDocument.model.sheets[record.nativeDocument.model.sheetOrder[0]].cellData[0][0].v = "Changed original workbook text";
  } else record.nativeDocument.model.pages[0].elements[0].text = "Changed original deck text";
}

test("native Office workbook and deck keep nonempty production models, independent reads and original receipts", async (t) => {
  const f = await nativeOwnerFixture(t);
  const models = await loadNativeOwnerModels();
  const seeded = await seedNativePersistentOwners(f.context);
  const office = seeded.evidence.notebook.office;
  const workbook = office.workbook.document.nativeDocument;
  const cells = workbook.model.sheets[workbook.model.sheetOrder[0]].cellData;
  models.workbook.assertWorkbookDocument(workbook);
  assert.equal(cells[0][0].v, seeded.state.notebook.document.title);
  assert.deepEqual([cells[0][1].v, cells[1][1].v, cells[0][2]], [12, 18, { f: "=SUM(B1:B2)", v: 30, t: 2 }]);
  const deck = office.deck.document.nativeDocument;
  models.deck.validateDeckDocument(deck);
  assert.equal(deck.model.pages[0].elements[0].text, seeded.state.notebook.document.title);
  assert.equal(deck.model.pages[0].elements[1].type, "shape");
  assert.match(deck.model.pages[0].notes, /retained speaker notes$/);
  for (const kind of ["workbook", "deck"]) {
    const expected = seeded.state.notebook.office[kind];
    assert.equal(expected.document.kind, kind);
    assert.equal(expected.document.revision, 1);
    assert.equal(expected.document.updatedAt, expected.receipt.updated_at);
    assert.deepEqual(models.officeNative.readNativeOfficeBytes(new TextEncoder().encode(expected.native_format)),
      { status: "opened", document: expected.document.nativeDocument });
    const calls = f.state.calls.filter((call) => ((call.command === "notebook.commit" || call.command === "notebook.get")
      && call.payload.document_id === expected.document.id) || (call.command === "notebook.operation_get"
      && call.payload.operation_id === expected.receipt.operation_id));
    assert.deepEqual(calls.map((call) => call.command), ["notebook.commit", "notebook.get", "notebook.operation_get"]);
    assert.equal(calls[0].payload.expected_revision, null);
    assert.equal(calls[0].payload.document.revision, 0);
    assert.equal(calls[0].payload.document.updatedAt, "");
  }
  f.reopen();
  const before = f.state.calls.length;
  const reopened = await readNativePersistentOwners(f.context, seeded.state, "after_reopen");
  assert.deepEqual(reopened.notebook.office, office);
  assert.ok(f.state.calls.slice(before).filter((call) => call.command.startsWith("notebook.") && call.command !== "notebook.inspect")
    .every((call) => call.payload.scope_token.auth_epoch === f.state.epoch));
  assert.equal(f.state.calls.filter((call) => call.command === "notebook.commit").length, 3);
});

test("native Office readback rejects changed content, identity, kind, revision and receipts without new mutations", async (t) => {
  for (const kind of ["workbook", "deck"]) {
    for (const mutation of ["content", "identity", "kind", "revision", "receipt", "operation_document"]) {
      const f = await nativeOwnerFixture(t);
      const seeded = await seedNativePersistentOwners(f.context);
      const expected = seeded.state.notebook.office[kind];
      const record = f.state.documents.get(expected.document.id);
      if (mutation === "content") changeOfficeContent(record);
      else if (mutation === "identity") {
        record.id = record.nativeDocument.id = "substituted-document-id";
        if (kind === "workbook") record.nativeDocument.model.id = record.id;
      } else if (mutation === "kind") {
        const otherKind = kind === "workbook" ? "deck" : "workbook";
        const other = structuredClone(seeded.state.notebook.office[otherKind].document);
        other.id = other.nativeDocument.id = record.id;
        other.title = other.nativeDocument.title = record.title;
        if (otherKind === "workbook") { other.nativeDocument.model.id = record.id; other.nativeDocument.model.name = record.title; }
        f.state.documents.set(record.id, other);
      } else if (mutation === "revision") record.revision++;
      else if (mutation === "receipt") f.state.operations.get(expected.receipt.operation_id).receipt.revision++;
      else {
        const operation = f.state.operations.get(expected.receipt.operation_id);
        operation.document = structuredClone(operation.document);
        changeOfficeContent(operation.document);
      }
      f.reopen();
      const writes = () => f.state.calls.filter((call) => /commit|checkpoint_put|\.save$|instance_create|publish|atomic_replace|delete/.test(call.command));
      const before = writes();
      await assert.rejects(readNativePersistentOwners(f.context, seeded.state), `${kind} ${mutation} is not continuity`);
      assert.deepEqual(writes(), before, `${kind} ${mutation} was not repaired or replayed`);
    }
  }
});

test("native Office seeding rejects changed commit acknowledgements or independent readback", async (t) => {
  for (const kind of ["workbook", "deck"]) {
    for (const fault of ["ack_payload", "ack_receipt", "read_payload", "read_receipt"]) {
      const f = await nativeOwnerFixture(t);
      const original = f.context.call;
      let injected = false;
      f.context.call = async (name, command, payload) => {
        const result = await original(name, command, payload);
        if (command === "notebook.commit" && payload.document.kind === kind) {
          if (fault === "ack_payload") { changeOfficeContent(result.document); changeOfficeContent(f.state.documents.get(payload.document_id)); injected = true; }
          if (fault === "ack_receipt") { result.receipt.updated_at = "2026-10-30T00:00:01.000Z"; injected = true; }
        }
        if (fault === "read_payload" && command === "notebook.get" && result?.kind === kind) {
          changeOfficeContent(result); injected = true;
        }
        if (fault === "read_receipt" && command === "notebook.operation_get" && result?.document?.kind === kind) {
          result.receipt.operation_id = "different-original-operation"; injected = true;
        }
        return result;
      };
      await assert.rejects(seedNativePersistentOwners(f.context), `${kind} ${fault} is not a confirmed seed`);
      assert.equal(injected, true);
      const before = f.state.calls.length;
      await assert.rejects(seedNativePersistentOwners(f.context), /already_attempted_no_replay/);
      assert.equal(f.state.calls.length, before);
      assert.equal(f.state.calls.filter((call) => call.command === "notebook.commit" && call.payload.document.kind === kind).length, 1);
    }
  }
});

test("native Office Unknown retains the original workbook or deck intent without replay", async (t) => {
  for (const kind of ["workbook", "deck"]) {
    const f = await nativeOwnerFixture(t);
    const original = f.context.call;
    f.context.call = async (name, command, payload) => {
      const result = await original(name, command, payload);
      if (command === "notebook.commit" && payload.document.kind === kind) throw new Error("Original Office transport outcome Unknown");
      return result;
    };
    await assert.rejects(seedNativePersistentOwners(f.context), /Unknown/);
    const before = f.state.calls.length;
    await assert.rejects(seedNativePersistentOwners(f.context), /already_attempted_no_replay/);
    assert.equal(f.state.calls.length, before);
    const intents = (await readFile(join(f.context.paths.root, "native-persistent-owner-intents.jsonl"), "utf8")).trim().split("\n").map(JSON.parse);
    const intent = intents.find((row) => row.command === "notebook.commit" && row.intent.document.kind === kind);
    assert.ok(intent);
    assert.equal(intent.intent.expected_revision, null);
    assert.equal(intent.intent.document_id, intent.intent.document.id);
    assert.deepEqual(intent.intent.scope_token, { owner_person_id: f.owner.person_id, workspace_id: f.owner.workspace_id });
    assert.ok(!JSON.stringify(intents).includes(f.state.epoch));
    assert.ok(f.state.operations.has(intent.intent.operation_id));
    assert.equal(f.state.calls.at(-1).command, "notebook.commit");
    assert.equal(f.state.calls.filter((call) => call.command === "notebook.commit" && call.payload.document.kind === kind).length, 1);
  }
});

test("native Notebook store2 rejects store1 before seeding and after reopening", async (t) => {
  for (const phase of ["seed", "after_reopen"]) {
    const f = await nativeOwnerFixture(t);
    const seeded = phase === "after_reopen" ? await seedNativePersistentOwners(f.context) : null;
    if (seeded) f.reopen();
    f.state.notebookStoreVersion = 1;
    const before = f.state.calls.length;
    if (seeded) {
      await assert.rejects(readNativePersistentOwners(f.context, seeded.state), /new_notebook_scope_mismatch/);
    } else {
      await assert.rejects(seedNativePersistentOwners(f.context), /new_notebook_scope_mismatch/);
      await assert.rejects(seedNativePersistentOwners(f.context), /already_attempted_no_replay/);
      assert.equal(f.state.operations.size, 0);
    }
    assert.deepEqual(f.state.calls.slice(before).map((call) => call.command), [
      "identity.auth_status", "desktop.version_maintenance", "notebook.inspect",
    ], "legacy store rejection dispatched no document mutation or readback");
  }
});

test("native Notebook store2 preserves owner scope and reopened auth epoch guards", async (t) => {
  for (const override of [{ owner_person_id: "f".repeat(64) }, { workspace_id: "f".repeat(32) }, { auth_epoch: null }]) {
    const f = await nativeOwnerFixture(t);
    f.state.notebookScopeOverrides = override;
    await assert.rejects(seedNativePersistentOwners(f.context), /new_notebook_scope_mismatch/);
    assert.equal(f.state.operations.size, 0);
    assert.deepEqual(f.state.calls.map((call) => call.command), [
      "identity.auth_status", "desktop.version_maintenance", "notebook.inspect",
    ]);
  }
  const f = await nativeOwnerFixture(t);
  const seeded = await seedNativePersistentOwners(f.context);
  f.state.pid++;
  const before = f.state.calls.length;
  await assert.rejects(readNativePersistentOwners(f.context, seeded.state), /new_notebook_original_auth_scope_not_reopened/);
  assert.deepEqual(f.state.calls.slice(before).map((call) => call.command), [
    "identity.auth_status", "desktop.version_maintenance", "notebook.inspect",
  ], "a new process cannot reuse the original auth epoch for owner continuity");
});

test("same process, missing original education instance, changed receipt, checkpoint or playlist are not continuity", async (t) => {
  for (const mutation of ["same_process", "instance", "receipt", "checkpoint", "playlist", "playlist_ref"]) {
    const f = await nativeOwnerFixture(t);
    const seeded = await seedNativePersistentOwners(f.context);
    if (mutation !== "same_process") f.reopen();
    if (mutation === "instance") f.state.instances = [];
    else if (mutation === "receipt") f.state.operations.get(seeded.state.notebook.receipt.operation_id).receipt.revision++;
    else if (mutation === "checkpoint") f.state.checkpoints.get(seeded.state.notebook.checkpoint.draft_id).generation++;
    else if (mutation === "playlist") f.state.media.playlists[0].name = "different";
    else if (mutation === "playlist_ref") f.state.media.playlists[0].entries[0].ref.itemId = "different-item";
    await assert.rejects(readNativePersistentOwners(f.context, seeded.state));
    assert.equal(f.state.calls.filter((call) => call.command === "component.instance_create").length, 1, "missing instance was not silently recreated");
  }
});

test("future education envelope or corrupt chunk is not replaced or treated as missing progress", async (t) => {
  for (const mutation of ["future", "chunk"]) {
    const f = await nativeOwnerFixture(t);
    const seeded = await seedNativePersistentOwners(f.context);
    f.reopen();
    if (mutation === "future") {
      const [path, bytes] = [...f.state.files].find(([path]) => path.endsWith("head-0.json"));
      const head = JSON.parse(Buffer.from(bytes).toString("utf8")); head.version = 99;
      f.state.files.set(path, [...Buffer.from(JSON.stringify(head))]);
    } else {
      const current = [...f.state.files].filter(([path]) => /head-[01]\.json$/u.test(path))
        .map(([path, bytes]) => ({ root: dirname(path), head: JSON.parse(Buffer.from(bytes).toString("utf8")) }))
        .sort((a, b) => b.head.revision - a.head.revision)[0];
      const path = `${current.root.replaceAll("\\", "/")}/chunks/${current.head.chunks[0].sha256}.bin`;
      f.state.files.set(path, [1, 2, 3]);
    }
    const mutationsBefore = f.state.calls.filter((call) => /atomic_replace|delete/.test(call.command)).length;
    await assert.rejects(readNativePersistentOwners(f.context, seeded.state));
    assert.equal(f.state.calls.filter((call) => /atomic_replace|delete/.test(call.command)).length, mutationsBefore);
  }
});

test("a native Unknown leaves the original semantic operation intent and is never seeded twice", async (t) => {
  const f = await nativeOwnerFixture(t);
  const original = f.context.call;
  f.context.call = async (name, command, payload) => {
    if (command === "notebook.commit") {
      await original(name, command, payload);
      throw new Error("Original transport outcome Unknown");
    }
    return original(name, command, payload);
  };
  await assert.rejects(seedNativePersistentOwners(f.context), /Unknown/);
  await assert.rejects(seedNativePersistentOwners(f.context), /already_attempted_no_replay/);
  const intent = JSON.parse((await readFile(join(f.context.paths.root, "native-persistent-owner-intents.jsonl"), "utf8")).trim());
  assert.equal(intent.command, "notebook.commit");
  assert.ok(f.state.operations.has(intent.intent.operation_id));
  assert.equal(f.state.calls.filter((call) => call.command === "notebook.commit").length, 1);
});

test("the production reading-state parser rejects future business state even inside a valid document container", async () => {
  const models = await loadNativeOwnerModels();
  assert.throws(() => models.reader.parseReaderState(new TextEncoder().encode(JSON.stringify({ format: "research-reader-state", version: 99 })), {}), /invalid_state/);
});

const emptyWorkbenchCredential = (channelId) => ({
  credential_ref: `credential.workbench.channel.${createHash("sha256").update(channelId).digest("hex").slice(0, 32)}`,
  credential_present: false, masked_tail: null, generation: 0,
});

async function savedConfigurationFixture(t) {
  const workspace = await mkdtemp(join(tmpdir(), "yichen-owner-settings-"));
  t.after(() => cleanupOwnedRoot(workspace));
  const fixtureRoot = join(workspace, ".validation/fresh"), root = join(workspace, ".validation/readback");
  await mkdir(root, { recursive: true });
  const identity = { person_id: "a".repeat(64), device_id: "b".repeat(32), account_name: "synthetic" };
  const paths = { workspace, fixtureRoot, root, installation: join(fixtureRoot, "installed-baseline"),
    data: join(fixtureRoot, "installed-baseline/data") };
  const existing = { channel_id: "retained_disabled", provider_id: "owner", adapter: "openai", channel_role: "chat",
    system_managed: false, enabled: false, native_web_search_enabled: false, base_url: "http://127.0.0.1:8/v1",
    auth_kind: "bearer", max_concurrent: 2, headers: { "X-Retained": "original" }, models: [], options: {} };
  const state = { calls: [], posts: [], applyUnknown: false, memeUnknown: false, pid: 123,
    catalog: { schema_version: "2.0", catalog_revision: 1, catalog_sha256: "c".repeat(64),
      channels: [{ channel: existing, credential: { ...emptyWorkbenchCredential(existing.channel_id),
        credential_present: true, masked_tail: "****old", generation: 3 }, routable: true, unavailable_reason: null }] },
    channels: { channels: [{ channel_id: "native", provider_id: "owner", adapter: "local_speech", channel_role: "tts",
      enabled: false, options: { voice_id: "user-imported-voice", reference_audio_path: "user-reference.wav", custom: [1, false, "keep"] } }] },
    settings: { roles: { primary_chat: { channel_id: "custom", model_id: "retained-model" } } },
    persona: { persona: { basic_persona: { name: "retained persona", instructions: ["one", "two"] },
      work_modes: [{ mode_id: "custom", personality: { style: "retained" } }] }, appearance: { avatar: "unchanged-original-bytes" },
      time: { timezone: "Asia/Hong_Kong", locked_timezone: null, default_timezone: "Asia/Shanghai",
        now: "2026-11-02T00:00:00.123456+08:00" }, basic_persona_revision: "static-revision" },
    module01: { schema_version: 1, revision: 4, personality_model: { binding: { channel_id: "custom", model_id: "retained-model" },
      revision: 7, user_max_concurrency: 3, generation: 1, status: "ready", probe: { checked_at: "old" } },
      context_limits: { max_context_tokens: 23456 } },
    sequence: { catalog: { generation: 1, created_at: "old", groups: [{ group_id: "custom", title: "retained group" }] },
      protocols: [{ protocol_id: "custom.protocol", group_id: "custom", metadata: { standard_registration_revision: 1 }, nodes: [{ id: "one" }] }],
      interface_catalog: { generation: 1, created_at: "old", interfaces: [
        { kind: "tool", ref_id: "generated.tool", source: "capability_registry", description: "derived old" },
        { kind: "mcp", ref_id: "custom.interface", source: "user-added", metadata: { option: "retained" } }] } },
    memes: { revision: 0, categories: [{ id: "old-default-1", name: "old default one", enabled: true },
      { id: "old-default-2", name: "old default two", enabled: true }], tags: [{ id: "tag", name: "retained tag", enabled: true }],
      items: [], command_profile: { prefix: "/retained", separator: ";" } },
    rows: { formal_memory: [{ record_id: "memory-original", modified_at: "2026-11-02T00:00:00Z", content_preview: "preview", content_preview_truncated: true }],
      social_organization_memberships: Array.from({ length: 7 }, (_, index) => ({ record_id: `membership:${index}`, notes: `retained-${index}` })) },
    content: { "formal_memory:memory-original": { record_id: "memory-original", content: "full-content-".repeat(4000),
      metadata: { mutation_capabilities: "real nested content is not advisory" } } } };
  const context = { identity, paths, report: {}, native: { findOwnedProcess: async (executable) => ({
    pid: state.pid, creation_ticks_utc: String(state.pid), executable }) }, call: async (name, command, payload) => {
    state.calls.push({ name, command, payload: structuredClone(payload) });
    if (command === "identity.auth_status") return { ...identity, phase: "authenticated", session_kind: "formal_device", personal_workspace_id: "d".repeat(32) };
    if (command === "desktop.version_maintenance") return { program_root: paths.installation, installation_root: paths.installation, data_root: paths.data };
    if (command === "llm.management.providers.snapshot") return structuredClone(state.catalog);
    if (command === "llm.management.providers.apply") {
      assert.equal(payload.expected_revision, state.catalog.catalog_revision);
      assert.equal(payload.mutation.credential_action, "keep");
      assert.equal(payload.mutation.channel.enabled, false);
      assert.equal(payload.mutation.channel.auth_kind, "bearer");
      assert.ok(!Object.hasOwn(payload.mutation, "credential_value"));
      assert.ok(!Object.hasOwn(payload.mutation, "expected_credential_generation"));
      assert.ok(!Object.hasOwn(payload.mutation.channel, "api_key"));
      if (state.applyRejected) {
        const row = { command, outcome: "rejected", stage: "submitted", code: "llm.workbench.providers.authentication_invalid" };
        context.report.commands.push(row);
        state.rejectionChange?.(row, context.report);
        throw Object.assign(new Error("configuration-and-credential-must-not-appear-in-evidence"),
          { semantic: true, commandBindingValid: false });
      }
      const old = state.catalog.catalog_revision++;
      state.catalog.catalog_sha256 = "e".repeat(64);
      const projection = { channel: structuredClone(payload.mutation.channel),
        credential: emptyWorkbenchCredential(payload.mutation.channel.channel_id), routable: true, unavailable_reason: null };
      state.projectionChange?.(projection);
      state.catalog.channels.push(projection);
      if (state.applyUnknown) throw new Error("owner_readback.transport_unknown_no_replay");
      return { catalog: { disposition: "applied", snapshot: structuredClone(state.catalog), receipt: {
        channel_id: payload.mutation.channel.channel_id, changed: true, expected_revision: old, previous_revision: old,
        catalog_revision: state.catalog.catalog_revision } }, runtime: { state: "applied" } };
    }
    if (command === "xingshi.formal.business.query") {
      if (state.badPage) return { dataset: payload.dataset, offset: payload.offset, records: [], truncated: true, next_offset: payload.offset };
      const all = state.rows[payload.dataset] ?? [], records = all.slice(payload.offset, payload.offset + payload.limit);
      const more = payload.offset + records.length < all.length;
      return { dataset: payload.dataset, offset: payload.offset, records: structuredClone(records),
        truncated: more, next_offset: more ? payload.offset + payload.limit : null, page_complete: true };
    }
    if (command === "xingshi.formal.business.get") {
      const bytes = Buffer.from(JSON.stringify(state.content[`${payload.dataset}:${payload.record_id}`]));
      let end = Math.min(bytes.length, payload.byte_offset + payload.max_output_bytes), chunkText;
      for (;;) {
        try { chunkText = new TextDecoder("utf-8", { fatal: true }).decode(bytes.subarray(payload.byte_offset, end)); break; }
        catch { end--; }
      }
      const chunk = bytes.subarray(payload.byte_offset, end);
      return { dataset: payload.dataset, record_id: payload.record_id, modified_at: payload.modified_at,
        byte_offset: payload.byte_offset, chunk_text: chunkText, chunk_bytes: chunk.length,
        total_bytes: state.oversizeDetail ? 256 * 1024 + 1 : bytes.length,
        next_offset: payload.byte_offset + chunk.length < bytes.length ? payload.byte_offset + chunk.length : null,
        mutation_capabilities: state.advisory ?? { update: false } };
    }
    throw new Error(`Unexpected native command: ${command}`);
  } };
  const ports = { front: async (path, body) => {
    if (body !== undefined) {
      state.posts.push({ path, body: structuredClone(body) });
      assert.equal(path, "/api/memes/mutate"); assert.equal(body.operation, "category.create");
      assert.equal(body.expected_revision, state.memes.revision);
      const category = { id: "custom-category-id", name: body.name, enabled: body.enabled };
      state.memes.categories.push(category); state.memes.revision++;
      if (state.memeUnknown) throw new Error("owner_readback.transport_unknown_no_replay");
      return { id: category.id, revision: state.memes.revision };
    }
    const value = { "/api/llm/channels": state.channels, "/api/settings": state.settings,
      "/api/hub/settings?include_prompt_preview=false": state.persona, "/api/module01/settings": state.module01,
      "/api/sequence": state.sequence, "/api/memes": state.memes }[path];
    assert.ok(value, `Unexpected frontend path: ${path}`); return structuredClone(value);
  } };
  const upgradeProjection = () => {
    state.pid++;
    state.module01.personality_model.generation++;
    state.module01.personality_model.status = "unresolved-derived-status";
    state.module01.personality_model.probe.checked_at = "new";
    state.sequence.catalog.generation++;
    state.sequence.interface_catalog.created_at = "new";
    state.sequence.interface_catalog.interfaces[0].description = "legitimate generated capability update";
    state.memes.categories = [{ id: "new-default", name: "\u9ed8\u8ba4", enabled: true }, state.memes.categories.find((row) => row.id === "custom-category-id")];
    state.memes.revision++;
    state.advisory = { update: true, derived_permission_changed: true };
    for (const rows of Object.values(state.rows)) for (const row of rows) row.mutation_capabilities = state.advisory;
  };
  return { context, ports, state, upgradeProjection };
}

const SAVED_ACCESS_STATUS = "xingshi.formal.external_access.status";
const SAVED_ACCESS_UNKNOWN = "xingshi.formal.external_access_unknown";
const SAVED_ACCESS_CHANGED = "xingshi.formal.external_access_changed";
const SAVED_QUERY = "xingshi.formal.business.query", SAVED_GET = "xingshi.formal.business.get";

function m00SavedTableFixture({ context }) {
  let now = 0;
  const owner = context.m00InitializationOwner = { person_id: context.identity.person_id,
    device_id: context.identity.device_id, personal_workspace_id: "d".repeat(32) };
  const available = { schema_version: 1, state: "available", reason: null, person_id: owner.person_id,
    personal_workspace_id: owner.personal_workspace_id, runtime_generation: 1, observed_at_unix_ms: 10,
    lifecycle_token: "synthetic-lifecycle-token-not-in-evidence" };
  const control = { calls: [], delays: [], available,
    clock: { now: () => now, pause: async (ms) => { control.delays.push(ms); now += ms; } },
    unavailable: (reason = SAVED_ACCESS_UNKNOWN) => ({ ...available, state: "unknown", reason, lifecycle_token: null }),
    reject: (command, code, { row = {}, error = {} } = {}) => {
      context.report.commands.push({ command, command_id: "upgrade-0123456789abcdef", code, outcome: "rejected", stage: "submitted", ...row });
      throw Object.assign(new Error(`${command}: ${code}`), { semantic: true, commandBindingValid: false, ...error });
    } };
  const call = context.call;
  context.report.commands = [];
  context.call = async (name, command, payload, options) => {
    if ([SAVED_ACCESS_STATUS, SAVED_QUERY, SAVED_GET].includes(command)) {
      const request = { command, payload: structuredClone(payload), options, at: now };
      control.calls.push(request);
      if (command === SAVED_ACCESS_STATUS) {
        assert.equal(name, "xingshi_external_access_status");
        assert.deepEqual(payload, {});
        return control.status?.(request) ?? available;
      }
      control.read?.(request);
    }
    return call(name, command, payload, options);
  };
  return control;
}

test("M00 saved owner table recovery observes beyond the short window and repeats only the refused page or chunk", async (t) => {
  const fixture = await savedConfigurationFixture(t), control = m00SavedTableFixture(fixture);
  let originalQuery = false, originalChunk = false;
  control.status = ({ at }) => at > 0 && at < 36_000 ? control.unavailable() : { ...control.available, runtime_generation: at ? 2 : 1 };
  control.read = ({ command, payload }) => {
    if (command === SAVED_QUERY && !originalQuery) {
      originalQuery = true;
      control.reject(command, SAVED_ACCESS_UNKNOWN);
    }
    if (command === SAVED_GET && payload.byte_offset > 0 && !originalChunk) {
      originalChunk = true;
      control.reject(command, SAVED_ACCESS_CHANGED);
    }
  };
  const snapshot = await readSavedOwnerConfiguration(fixture.context, fixture.ports, control.clock);
  assert.deepEqual(snapshot.tables.formal_memory.records["memory-original"].content, fixture.state.content["formal_memory:memory-original"]);
  const pages = control.calls.filter((row) => row.command === SAVED_QUERY && row.payload.dataset === "formal_memory");
  assert.equal(pages.length, 2);
  assert.deepEqual(pages[0].payload, pages[1].payload);
  assert.equal(pages[0].options, undefined, "ordinary read budget is unchanged");
  assert.ok(pages[1].at >= 36_000);
  const chunks = control.calls.filter((row) => row.command === SAVED_GET);
  assert.equal(chunks.length, 3);
  assert.equal(chunks[0].payload.byte_offset, 0);
  assert.deepEqual(chunks[1].payload, chunks[2].payload);
  for (const retry of [pages[1], chunks[2]]) {
    const previous = control.calls[control.calls.indexOf(retry) - 1];
    assert.equal(previous.command, SAVED_ACCESS_STATUS);
    assert.equal(previous.at, retry.at);
    assert.deepEqual(retry.options, { timeoutMs: 10_000 });
  }
  assert.deepEqual(control.delays.slice(0, 6), [250, 500, 1000, 2000, 4000, 4000]);
  const refusals = fixture.context.report.saved_owner_table_read_refusals;
  assert.deepEqual(refusals.filter((row) => row.outcome === "rejected"), [
    { command: SAVED_QUERY, dataset: "formal_memory", native_code: SAVED_ACCESS_UNKNOWN, caller_code: null,
      outcome: "rejected", stage: "submitted", command_id: "upgrade-0123456789abcdef" },
    { command: SAVED_GET, dataset: "formal_memory", native_code: SAVED_ACCESS_CHANGED, caller_code: null,
      outcome: "rejected", stage: "submitted", command_id: "upgrade-0123456789abcdef" },
  ]);
  assert.doesNotMatch(JSON.stringify(refusals), /synthetic-lifecycle-token|memory-original|full-content/);
  assert.equal(fixture.state.posts.length, 0);
  assert.ok(!fixture.state.calls.some((row) => row.command === "llm.management.providers.apply"));
});

test("M00 saved owner table recovery shares one 120-second observation cutoff across reads", async (t) => {
  const fixture = await savedConfigurationFixture(t), control = m00SavedTableFixture(fixture);
  let queryCount = 0;
  control.status = ({ at }) => at > 0 && (at < 36_000 || queryCount > 1) ? control.unavailable() : control.available;
  control.read = ({ command }) => {
    if (command === SAVED_QUERY && ++queryCount === 1) control.reject(command, SAVED_ACCESS_UNKNOWN);
    if (command === SAVED_GET) control.reject(command, SAVED_ACCESS_CHANGED);
  };
  await assert.rejects(readSavedOwnerConfiguration(fixture.context, fixture.ports, control.clock), (error) => {
    assert.equal(error.message, "owner_readback.saved_table_access_unsettled");
    const failure = error.savedTableReadFailure;
    assert.equal(failure.observation, "unsettled");
    assert.equal(failure.observation_budget_ms, 120_000);
    assert.equal(failure.command, SAVED_ACCESS_STATUS);
    assert.equal(failure.native_code, SAVED_ACCESS_UNKNOWN);
    assert.equal(failure.retry_of.command, SAVED_GET);
    assert.equal(failure.retry_of.native_code, SAVED_ACCESS_CHANGED);
    return true;
  });
  assert.equal(control.clock.now(), 120_000);
  assert.equal(control.calls.filter((row) => row.command === SAVED_GET).length, 1);
  assert.ok(control.calls.filter((row) => row.options).every(({ at, options }) =>
    at < 120_000 && options.timeoutMs <= Math.min(10_000, 120_000 - at)));
  assert.equal(fixture.state.posts.length, 0);
});

test("M00 saved owner table reads stop on unsafe status, hard codes, unbound replies, and unknown RPCs", async (t) => {
  const timeout = { row: { outcome: "unknown", stage: "timed_out_unknown" }, error: { semantic: false } };
  const cases = [
    ["wrong person", (c) => { c.status = () => ({ ...c.available, person_id: "f".repeat(64) }); },
      "owner_readback.saved_table_access_owner_mismatch", null, 0, 1],
    ["wrong workspace during recovery", (c) => { c.read = ({ command }) => c.reject(command, SAVED_ACCESS_UNKNOWN);
      c.status = ({ at }) => at ? { ...c.available, personal_workspace_id: "f".repeat(32) } : c.available; },
      "owner_readback.saved_table_access_owner_mismatch", null, 1, 2],
    ["malformed available", (c) => { c.status = () => ({ ...c.available, lifecycle_token: null }); },
      "owner_readback.saved_table_access_status_invalid", null, 0, 1],
    ["offline recovery", (c) => { c.status = () => c.unavailable("xingshi.offline_recovery_active"); },
      "xingshi.offline_recovery_active", "xingshi.offline_recovery_active", 0, 1],
    ["locked", (c) => { c.status = () => ({ ...c.available, state: "locked", reason: "xingshi.formal.external_access_locked" }); },
      "xingshi.formal.external_access_locked", "xingshi.formal.external_access_locked", 0, 1],
    ["identity rejection", (c) => { c.read = ({ command }) => c.reject(command, "identity.session_changed"); },
      "identity.session_changed", "identity.session_changed", 1, 1],
    ["unlisted code", (c) => { c.read = ({ command }) => c.reject(command, `${SAVED_ACCESS_UNKNOWN}_other`); },
      `${SAVED_ACCESS_UNKNOWN}_other`, `${SAVED_ACCESS_UNKNOWN}_other`, 1, 1],
    ["mismatched code", (c) => { c.read = ({ command }) => c.reject(command, SAVED_ACCESS_UNKNOWN, { row: { code: SAVED_ACCESS_CHANGED } }); },
      "owner_readback.saved_table_read_unbound", null, 1, 1],
    ["late reply", (c) => { c.read = ({ command }) => c.reject(command, SAVED_ACCESS_UNKNOWN, { row: { late_result: {} } }); },
      "owner_readback.saved_table_read_unbound", null, 1, 1],
    ["unknown business read", (c) => { c.read = ({ command }) => c.reject(command, "test.native_outcome_unknown", timeout); },
      "test.native_outcome_unknown", null, 1, 1],
    ["unknown status observation", (c) => { c.read = ({ command }) => c.reject(command, SAVED_ACCESS_CHANGED);
      c.status = ({ at, command }) => at ? c.reject(command, "test.native_outcome_unknown", timeout) : c.available; },
      "test.native_outcome_unknown", null, 1, 2],
  ];
  for (const [label, configure, code, nativeCode, businessCount, statusCount] of cases) await t.test(label, async (t) => {
    const fixture = await savedConfigurationFixture(t), control = m00SavedTableFixture(fixture);
    configure(control);
    await assert.rejects(readSavedOwnerConfiguration(fixture.context, fixture.ports, control.clock), (error) => {
      assert.equal(error.message, code);
      assert.equal(error.savedTableReadFailure.native_code, nativeCode);
      assert.equal(error.savedTableReadFailure.dataset, "formal_memory");
      if (statusCount > 1) assert.equal(error.savedTableReadFailure.retry_of.command, SAVED_QUERY);
      return true;
    });
    assert.equal(control.calls.filter((row) => row.command === SAVED_ACCESS_STATUS).length, statusCount);
    assert.equal(control.calls.filter((row) => row.command === SAVED_QUERY).length, businessCount);
    assert.equal(control.calls.filter((row) => row.command === SAVED_GET).length, 0);
    assert.equal(fixture.state.posts.length, 0);
  });
});

test("M00 saved owner table recovery never resends the earlier configuration writes", async (t) => {
  const fixture = await savedConfigurationFixture(t), control = m00SavedTableFixture(fixture), state = {};
  let attempted = false;
  control.read = ({ command }) => {
    if (!attempted) { attempted = true; control.reject(command, SAVED_ACCESS_CHANGED); }
  };
  const snapshot = await seedSavedOwnerConfiguration(fixture.context, state, fixture.ports, "f".repeat(24));
  assert.equal(snapshot.tables.formal_memory.complete_public_listing, true);
  assert.equal(state.savedConfigurationPhase, "seed_completed");
  assert.equal(control.calls.filter((row) => row.command === SAVED_QUERY && row.payload.dataset === "formal_memory").length, 2);
  await assert.rejects(seedSavedOwnerConfiguration(fixture.context, state, fixture.ports, "f".repeat(24)), /already_attempted_no_replay/);
  assert.equal(fixture.state.calls.filter((row) => row.command === "llm.management.providers.apply").length, 1);
  assert.equal(fixture.state.posts.length, 1);
  assert.equal(fixture.state.posts[0].body.operation, "category.create");
});

test("owner settings seed is normal disabled-channel/category management, with full values and honest empty/list/detail coverage", async (t) => {
  const fixture = await savedConfigurationFixture(t), state = {};
  t.mock.method(globalThis, "fetch", async () => { throw new Error("network is forbidden in this fixture"); });
  const before = await seedSavedOwnerConfiguration(fixture.context, state, fixture.ports, "f".repeat(24));
  assert.equal(state.savedConfigurationPhase, "seed_completed");
  assert.equal(fixture.state.calls.filter((row) => row.command === "llm.management.providers.apply").length, 1);
  assert.equal(fixture.state.posts.length, 1); assert.equal(fixture.state.posts[0].body.operation, "category.create");
  assert.equal(before.workbench.channels[state.savedWorkbenchFixture.channel_id].channel.max_concurrent, 3);
  assert.equal(before.workbench.channels[state.savedWorkbenchFixture.channel_id].channel.enabled, false);
  assert.equal(before.meme_library.items.length, 0); assert.equal(Object.keys(before.tables).length, 13);
  assert.ok(fixture.state.calls.filter((row) => row.command === "xingshi.formal.business.get").length > 1, "full long content uses real chunk coordinates");
  assert.ok(!fixture.state.calls.some((row) => row.command === "xingshi.formal.business.get" && row.payload.dataset === "social_organization_memberships"));
  fixture.upgradeProjection();
  const after = await readSavedOwnerConfiguration(fixture.context, fixture.ports);
  after.meme_fixture = structuredClone(state.savedMemeFixture);
  assert.doesNotThrow(() => assertSavedOwnerConfiguration(before, after));
  const summary = savedConfigurationSummary(after, state.savedWorkbenchFixture);
  assert.equal(summary.tables.event_records.empty, true); assert.equal(summary.tables.event_records.nonempty_preservation_exercised, false);
  assert.equal(summary.tables.event_records.full_content_readback, false);
  assert.equal(summary.tables.formal_memory.full_content_readback, true);
  assert.equal(summary.tables.social_organization_memberships.rows, 7); assert.equal(summary.tables.social_organization_memberships.full_content_readback, false);
  assert.equal(summary.meme_empty_library.default_named_categories, 1); assert.equal(summary.meme_empty_library.categories, 2);
  assert.equal(summary.meme_empty_library.nonempty_library_upgrade_supported, false);
  assert.equal(summary.user_additional_interface_count, null); assert.equal(summary.raw_secret_bytes_read, false);
  const intents = await readFile(join(fixture.context.paths.root, "native-persistent-owner-intents.jsonl"), "utf8");
  assert.equal(intents.trim().split("\n").length, 2); assert.ok(!intents.includes("credential_value"));
});

test("emitted saved-owner and CPU fixture requests satisfy the real frozen validators and category owner handler", async (t) => {
  const fixture = await savedConfigurationFixture(t), state = {};
  await seedSavedOwnerConfiguration(fixture.context, state, fixture.ports, "a".repeat(24));
  const apply = fixture.state.calls.find((row) => row.command === "llm.management.providers.apply").payload;
  const projection = fixture.state.catalog.channels.find((row) => row.channel.channel_id === state.savedWorkbenchFixture.channel_id);
  const cpu = await installedCpuSpeechFixture(t);
  await runOptionalInstalledCpuSpeech(cpu.context, cpu.preservation, cpu.options);
  const input = { apply, projection, retained_projection: fixture.state.catalog.channels[0], root: fixture.context.paths.root,
    category: fixture.state.posts[0].body,
    cpu_channel: cpu.state.front.find((row) => row.path === "/api/llm/channels" && row.body).body,
    cpu_reference: cpu.state.front.find((row) => row.path === "/api/llm/sovits/references/import").body };
  const program = String.raw`
import copy,json,re,sys
from pathlib import Path
from types import SimpleNamespace
from pydantic import ValidationError
from core.yichen_llm_workbench.contracts import ChannelConfig
from core.yichen_llm_workbench.v2.config import ConfigError,validate_json_value
from core.yichen_llm_workbench.v2.provider_management import ProviderCatalogApplyRequest,ProviderChannelProjection
from core.yichen_llm_workbench.v2.credential_store import channel_credential_ref
from core.beichen_hub.memes.commands import validate_name,DEFAULT_PROFILE
from core.beichen_hub.memes.service import MemeLibraryService,MemeLibraryError
from core.beichen_hub.native_frontend import NativePseudoFrontend
from core.beichen_hub.local_model_management import _reference_bytes
from core.llm_core.contracts import ChannelConfig as BeichenChannelConfig

case=json.loads(sys.stdin.buffer.read().decode('utf-8'))
envelope={'schema_version':'2.0','operation':'llm.management.providers.apply',**case['apply']}
request=validate_json_value(ProviderCatalogApplyRequest,envelope)
channel=request.mutation.channel.model_dump(mode='json')
assert channel==case['apply']['mutation']['channel']
assert channel['enabled'] is False and channel['auth_kind']=='bearer'
assert request.mutation.credential_action=='keep'
assert 'credential_value' not in case['apply']['mutation'] and 'api_key' not in channel
ChannelConfig.model_validate({**channel,'api_key':''})
projection=validate_json_value(ProviderChannelProjection,case['projection'])
validate_json_value(ProviderChannelProjection,case['retained_projection'])
assert projection.credential.credential_ref==channel_credential_ref(channel['channel_id'])
assert projection.credential.credential_present is False and projection.credential.masked_tail is None
assert projection.credential.generation==0

old=copy.deepcopy(envelope)
old['mutation']['channel']['auth_kind']='none'
try:
    validate_json_value(ProviderCatalogApplyRequest,old)
except ConfigError:
    pass
else:
    raise AssertionError('the recorded invalid a04 request must fail the frozen validator')
try:
    ChannelConfig.model_validate({**old['mutation']['channel'],'api_key':''})
except ValidationError as error:
    assert any(row['type']=='provider_authentication_invalid' for row in error.errors(include_input=False))
else:
    raise AssertionError('OpenAI cannot use auth_kind none even when disabled')
try:
    ChannelConfig.model_validate({**channel,'enabled':True,'api_key':''})
except ValidationError as error:
    assert any(row['type']=='provider_credential_required' for row in error.errors(include_input=False))
else:
    raise AssertionError('the credentialless witness must not be enabled')
for credential in (None,{**case['projection']['credential'],'credential_ref':channel_credential_ref('wrong-channel')}):
    try:
        validate_json_value(ProviderChannelProjection,{**case['projection'],'credential':credential})
    except ConfigError:
        pass
    else:
        raise AssertionError('bearer projection must carry the channel-bound public credential reference')

payload=case['category']
assert set(payload)=={'operation','name','enabled','expected_revision'}
assert payload['operation']=='category.create' and payload['enabled'] is True
assert validate_name(payload['name'],DEFAULT_PROFILE)==payload['name']
library=MemeLibraryService(Path(case['root'])/'contract-category')
before=library.snapshot()
assert before['revision']==payload['expected_revision'] and before['items']==[]
frontend=object.__new__(NativePseudoFrontend)
frontend.application=SimpleNamespace(meme_library=library)
result=frontend._mutate_meme_library(payload)
assert set(result)=={'id','revision'} and re.fullmatch(r'c_[0-9a-f]{32}',result['id'])
assert result['revision']==before['revision']+1
after=library.snapshot()
assert after['items']==[] and len(after['categories'])==len(before['categories'])+1
assert {'id':result['id'],'name':payload['name'],'enabled':True} in after['categories']
try:
    frontend._mutate_meme_library(payload)
except MemeLibraryError as error:
    assert error.code=='revision_conflict'
else:
    raise AssertionError('the original category mutation must not be silently repeated')
try:
    frontend._mutate_meme_library({**payload,'expected_revision':after['revision'],'unknown_field':True})
except MemeLibraryError as error:
    assert error.code=='invalid_request'
else:
    raise AssertionError('the public handler must reject unknown fields')
assert library.snapshot()==after

cpu={key:value for key,value in case['cpu_channel'].items() if key in BeichenChannelConfig.model_fields}
validated=BeichenChannelConfig.model_validate(cpu)
assert validated.enabled and validated.adapter=='gpt_sovits_minimal'
assert validated.options['voice']=='official-base' and validated.options['mode']=='cpu_fp32'
assert validated.options['num_threads']==4
assert _reference_bytes(case['cpu_reference'])
print(json.dumps({'frozen_workbench_request':True,'recorded_a04_rejected':True,'canonical_public_projection':True,
    'isolated_category_owner_roundtrip':True,'cpu_channel_and_reference_shape':True,'live_app_or_model_calls':0}))
`;
  const result = spawnSync(process.env.YICHEN_VERIFY_PYTHON || "python", ["-c", program], {
    cwd: fileURLToPath(new URL("../../", import.meta.url)), env: { ...process.env, PYTHONDONTWRITEBYTECODE: "1" },
    input: JSON.stringify(input), encoding: "utf8", timeout: 30_000, maxBuffer: 128 * 1024,
  });
  assert.ifError(result.error);
  assert.equal(result.status, 0, result.stderr);
  assert.deepEqual(JSON.parse(result.stdout), { frozen_workbench_request: true, recorded_a04_rejected: true,
    canonical_public_projection: true, isolated_category_owner_roundtrip: true, cpu_channel_and_reference_shape: true, live_app_or_model_calls: 0 });
});

test("saved-owner acknowledgement rejects missing, noncanonical or nonempty bearer credentials before category writes", async (t) => {
  for (const change of [
    (row) => { row.credential = null; },
    (row) => { row.credential.credential_ref = emptyWorkbenchCredential("wrong-channel").credential_ref; },
    (row) => { row.credential.credential_present = true; },
    (row) => { row.credential.masked_tail = "****unexpected"; },
    (row) => { row.credential.generation = 1; },
  ]) {
    const fixture = await savedConfigurationFixture(t), state = {};
    fixture.state.projectionChange = change;
    await assert.rejects(seedSavedOwnerConfiguration(fixture.context, state, fixture.ports, "b".repeat(24)), /saved_workbench_fixture_changed/);
    assert.equal(state.savedConfigurationPhase, "held_no_replay"); assert.equal(fixture.state.posts.length, 0);
    await assert.rejects(seedSavedOwnerConfiguration(fixture.context, state, fixture.ports, "b".repeat(24)), /already_attempted_no_replay/);
    assert.equal(fixture.state.calls.filter((row) => row.command === "llm.management.providers.apply").length, 1);
  }
});

test("native owner rejection evidence retains only a causal structured code, never exception messages or payloads", async (t) => {
  for (const change of [null,
    (row) => { row.code = "not-a-code: secret-configuration"; },
    (row) => { row.code = { code: "secret-configuration" }; },
    (row) => { row.command = "unrelated.command"; },
    (row) => { row.outcome = "unknown"; }, (row) => { row.stage = "completed"; },
    (row) => { row.late_result = {}; }, (row) => { row.timed_out = true; },
    (row, report) => { report.commands = [...report.commands]; },
    (row, report) => { report.commands.push({ ...row }); },
  ]) {
    const fixture = await savedConfigurationFixture(t), state = {};
    fixture.context.report.commands = [];
    fixture.state.applyRejected = true; fixture.state.rejectionChange = change;
    await assert.rejects(seedSavedOwnerConfiguration(fixture.context, state, fixture.ports, "c".repeat(24)), /must-not-appear/);
    assert.equal(state.savedConfigurationPhase, "held_no_replay"); assert.equal(fixture.state.posts.length, 0);
    assert.equal(fixture.state.catalog.catalog_revision, 1);
    assert.deepEqual(fixture.context.ownerMutationRejection, change === null ? {
      command: "llm.management.providers.apply", code: "llm.workbench.providers.authentication_invalid",
      outcome: "rejected", stage: "submitted", semantic: true, command_binding_valid: false,
    } : null);
    assert.ok(!JSON.stringify(fixture.context.ownerMutationRejection).includes("configuration-and-credential"));
    assert.ok(beforeUpgrade.toString().includes("native_rejection: context.ownerMutationRejection ??"));
  }
});

test("owner settings comparison rejects overwritten channels/persona/sequence/body or lost custom meme categories, not advisory permissions", async (t) => {
  const fixture = await savedConfigurationFixture(t), state = {};
  const before = await seedSavedOwnerConfiguration(fixture.context, state, fixture.ports, "1".repeat(24));
  fixture.upgradeProjection();
  const after = await readSavedOwnerConfiguration(fixture.context, fixture.ports);
  for (const change of [
    (value) => { value.beichen.channels.native.options.voice_id = "official-default-overwrite"; },
    (value) => { value.beichen.roles.primary_chat.model_id = "default-overwrite"; },
    (value) => { value.workbench.channels[state.savedWorkbenchFixture.channel_id].channel.headers["X-Owner-Continuity"] = "overwritten"; },
    (value) => { value.persona.persona.basic_persona.name = "default-overwrite"; },
    (value) => { value.module01.personality_model.user_max_concurrency = 1; },
    (value) => { value.sequence.nongenerated_interface_cards["mcp:custom.interface"].metadata.option = "overwritten"; },
    (value) => { value.tables.formal_memory.records["memory-original"].content.content += "changed beyond preview"; },
    (value) => { value.tables.formal_memory.records["memory-original"].content.metadata.mutation_capabilities = "actual content changed"; },
    (value) => { value.tables.formal_memory.records["memory-original"].listing.modified_at = "2026-11-03T01:57:06.880Z"; },
    (value) => { delete value.tables.formal_memory.records["memory-original"]; },
    (value) => { delete value.meme_library.categories["custom-category-id"]; },
    (value) => { value.meme_library.categories.extra = { id: "extra", name: "extra default", enabled: true }; },
    (value) => { value.meme_library.items.push({ id: "unexpected-image" }); },
    (value) => { value.meme_library.revision = before.meme_library.revision - 1; },
  ]) {
    const changed = structuredClone(after); change(changed);
    assert.throws(() => assertSavedOwnerConfiguration(before, changed), /owner_readback.saved_/);
  }
  after.tables.relationship_account_bindings.records["new-account"] = { listing: { record_id: "new-account" } };
  assert.throws(() => assertSavedOwnerConfiguration(before, after), /saved_table_original_record_changed/,
    "a new account mapping is not an index timestamp refresh");
  delete after.tables.relationship_account_bindings.records["new-account"];
  after.tables.formal_memory.records["new-memory"] = { listing: { record_id: "new-memory" } };
  assert.doesNotThrow(() => assertSavedOwnerConfiguration(before, after), "normal new rows do not erase old-row preservation");
});

test("unknown disabled-channel or category mutation is frozen with original intent and never replayed", async (t) => {
  for (const unknown of ["applyUnknown", "memeUnknown"]) {
    const fixture = await savedConfigurationFixture(t), state = {};
    fixture.state[unknown] = true;
    await assert.rejects(seedSavedOwnerConfiguration(fixture.context, state, fixture.ports, "2".repeat(24)), /unknown_no_replay/);
    assert.equal(state.savedConfigurationPhase, "held_no_replay");
    await assert.rejects(seedSavedOwnerConfiguration(fixture.context, state, fixture.ports, "2".repeat(24)), /already_attempted_no_replay/);
    assert.equal(fixture.state.calls.filter((row) => row.command === "llm.management.providers.apply").length, 1);
    assert.equal(fixture.state.posts.length, unknown === "applyUnknown" ? 0 : 1);
  }
});

test("public table pagination and detail byte limits fail closed instead of claiming truncated preservation", async (t) => {
  for (const invalid of ["badPage", "oversizeDetail"]) {
    const fixture = await savedConfigurationFixture(t);
    fixture.state[invalid] = true;
    await assert.rejects(readSavedOwnerConfiguration(fixture.context, fixture.ports), /saved_table_(page_invalid|detail_chunk_invalid)/);
    assert.equal(fixture.state.posts.length, 0);
    assert.ok(!fixture.state.calls.some((row) => row.command === "llm.management.providers.apply"));
  }
});

test("UTF-8 detail near the byte ceiling preserves all characters across the final short chunk", async (t) => {
  const fixture = await savedConfigurationFixture(t);
  const body = fixture.state.content["formal_memory:memory-original"];
  const overhead = Buffer.byteLength(JSON.stringify({ ...body, content: "" }));
  body.content = "\u6c49".repeat(Math.floor((256 * 1024 - overhead) / 3));
  const snapshot = await readSavedOwnerConfiguration(fixture.context, fixture.ports);
  assert.equal(snapshot.tables.formal_memory.records["memory-original"].content.content, body.content);
  assert.equal(fixture.state.calls.filter((row) => row.command === "xingshi.formal.business.get").length, 9);
});

test("Beichen model set order is not a saved-value change, while real members and public credential metadata remain visible", async (t) => {
  const fixture = await savedConfigurationFixture(t);
  const channel = fixture.state.channels.channels[0];
  channel.models = [{ model_id: "sample", provider_model: "sample", operations: ["chat", "image_understanding"],
    capabilities: ["offline", "tool_calling"], default_parameters: { stop: ["first", "second"] } }];
  fixture.state.catalog.channels[0].channel.models = structuredClone(channel.models);
  channel.credential_ref = "OWNER_ENV_REF"; channel.api_key_present = true; channel.credential_ref_present = true;
  const before = await readSavedOwnerConfiguration(fixture.context, fixture.ports);
  channel.models[0].operations.reverse(); channel.models[0].capabilities.reverse();
  fixture.state.catalog.channels[0].channel.models[0].operations.reverse();
  fixture.state.catalog.channels[0].channel.models[0].capabilities.reverse();
  const after = await readSavedOwnerConfiguration(fixture.context, fixture.ports);
  assert.deepEqual(after.beichen, before.beichen);
  assert.deepEqual(after.workbench.channels, before.workbench.channels);
  assert.equal(after.beichen.channels.native.credential_ref, "OWNER_ENV_REF");
  assert.equal(after.beichen.channels.native.api_key_present, true);
  channel.models[0].capabilities.push("real-new-member");
  assert.notDeepEqual((await readSavedOwnerConfiguration(fixture.context, fixture.ports)).beichen, before.beichen);
  channel.models[0].capabilities.pop(); channel.models[0].default_parameters.stop.reverse();
  assert.notDeepEqual((await readSavedOwnerConfiguration(fixture.context, fixture.ports)).beichen, before.beichen);
  fixture.state.catalog.channels[0].channel.models[0].capabilities.push("real-new-member");
  assert.notDeepEqual((await readSavedOwnerConfiguration(fixture.context, fixture.ports)).workbench.channels, before.workbench.channels);
});

function speechPcmWave() {
  const samples = [0, 1000, -2000, 32767, -32768, 0, 500, -500], bytes = Buffer.alloc(44 + samples.length * 2);
  bytes.write("RIFF"); bytes.writeUInt32LE(bytes.length - 8, 4); bytes.write("WAVEfmt ", 8);
  bytes.writeUInt32LE(16, 16); bytes.writeUInt16LE(1, 20); bytes.writeUInt16LE(1, 22);
  bytes.writeUInt32LE(32000, 24); bytes.writeUInt32LE(64000, 28); bytes.writeUInt16LE(2, 32); bytes.writeUInt16LE(16, 34);
  bytes.write("data", 36); bytes.writeUInt32LE(samples.length * 2, 40);
  samples.forEach((value, index) => bytes.writeInt16LE(value, 44 + index * 2));
  return bytes;
}

async function installedCpuSpeechFixture(t) {
  const fixture = await savedConfigurationFixture(t), { context } = fixture;
  const cpu = { channel_id: "gpt_sovits_minimal", provider_id: "gpt_sovits_minimal", adapter: "gpt_sovits_minimal",
    channel_role: "tts", enabled: false, base_url: "", auth_kind: "none", api_key_present: false, credential_ref_present: false,
    max_concurrent: 1, headers: {}, models: [{ model_id: "retained-native", provider_model: "retained-name",
      operations: ["text_to_speech"], capabilities: ["offline", "audio_output"], default_parameters: { speed: 1.23 } }],
    options: { voice: "retained-user-voice", mode: "gpu_fp16", num_threads: 2, idle_unload_seconds: 300, temperature: 0.43,
      speed: 1.12, top_k: 7, top_p: 0.9, pause_length: 0.4, text_language: "zh",
      references: { "retained-user-voice": { audio: "references/user.wav", text: "retained", language: "en" } } } };
  const primary = { channel_id: "internal_owner_primary", provider_id: "synthetic_internal_owner", adapter: "openai", channel_role: "chat",
    enabled: true, base_url: "http://127.0.0.1:12345/v1", auth_kind: "bearer", headers: { "X-Retained": "keep" }, models: [{ model_id: MODEL, provider_model: MODEL }] };
  const state = { channels: { channels: [primary, cpu] }, settings: { roles: {
    primary_chat: { enabled: true, channel_id: primary.channel_id, model_id: MODEL }, tts: null,
    stt: { enabled: false, channel_id: "retained-stt", model_id: "retained-stt-model" }, vision: null, embedding: null, rerank: null } },
    front: [], downloads: [], syntheses: 0, referenceReads: 0, audio: speechPcmWave(), now: 0, workerObservations: [],
    programRoot: join(context.paths.installation, "releases", "d".repeat(64)) };
  const referenceName = "synthetic-reference.wav", referenceText = "Synthetic installed CPU reference transcript.";
  const voiceReference = { slot: "reference", name: referenceName, bytes: state.audio.length, path: join(context.paths.root, referenceName) };
  const voiceConfigPath = join(context.paths.root, "voice.json");
  await writeFile(voiceConfigPath, JSON.stringify({ schema_version: 1, reference_text: referenceText, inputs: [voiceReference] }), { flag: "wx" });
  const nativeCall = context.call;
  context.call = async (name, command, payload) => {
    const value = await nativeCall(name, command, payload);
    return command === "desktop.version_maintenance" ? { ...value, program_root: state.programRoot } : value;
  };
  const preservation = { kind: "internal_release_owner_readback", schema_version: 1, phase: "after_upgrade", status: "passed",
    state: "readback_completed", auth_mode: "normal", same_person_device_and_data_root: true,
    conversation: { acknowledged: true }, saved_user_configuration: { original_public_values_unchanged: true } };
  const preservationPath = join(context.paths.root, "owner-readback-after.json"), preservationText = JSON.stringify(preservation, null, 2) + "\n";
  await writeFile(preservationPath, preservationText, { flag: "wx" });
  const ports = { front: async (path, body) => {
    state.front.push({ path, body: structuredClone(body) });
    assert.equal(await readFile(preservationPath, "utf8"), preservationText, "preservation verdict precedes and survives every speech call");
    if (!state.fresh && !state.managed) assert.equal(context.report.owner_readback.after.status, "passed");
    if (body === undefined) {
      if (path === "/api/settings") return structuredClone(state.settings);
      assert.equal(path, "/api/llm/channels");
      const result = structuredClone(state.channels);
      if (state.syntheses > 0 && !state.omitHealth) {
        const effective = { ok: true, voice: "official-base", effective_mode: "cpu_fp32", effective_options: { mode: "cpu_fp32", num_threads: 4 },
          torch_num_threads: 4, torch_version: "2.10.0+cpu", detected_precision: "float32", sessions: [{ cuda_requested: false, providers: ["CPUExecutionProvider"] }],
          worker_pid: state.changeWorker && state.syntheses === 2 ? 9001 : 9000, engine_loads: 1,
          request_index: state.syntheses, engine_reused: state.syntheses > 1 };
        if (state.omitWorkerPid) delete effective.worker_pid;
        if (state.omitWorkerReuse) delete effective.engine_loads;
        if (state.gpuHealth) effective.effective_mode = "gpu_fp16";
        result.runtime = { channels: { gpt_sovits_minimal: { channel_id: "gpt_sovits_minimal", status: "ready", verified_inference: true, effective } } };
      }
      return result;
    }
    if (path === "/api/llm/sovits/references/import") {
      assert.deepEqual(Object.keys(body).sort(), ["content_base64", "file_name", "voice_id"]);
      assert.equal(body.file_name, referenceName);
      return { voice_id: "official-base", file_name: body.file_name, audio: `references/reference-${"c".repeat(32)}.wav`,
        size_bytes: state.audio.length, content_sha256: state.badReferenceHash ? "0".repeat(64)
          : (await import("node:crypto")).createHash("sha256").update(Buffer.from(body.content_base64, "base64")).digest("hex") };
    }
    if (path === "/api/llm/channels") {
      if ((state.managed || state.localPrimary) && /^internal_(?:managed|fresh)_cpu_/.test(body.channel_id)) {
        const { api_key: _private, ...definition } = structuredClone(body);
        state.channels.channels.push(definition);
        return structuredClone(state.channels);
      }
      assert.equal(body.original_channel_id, "gpt_sovits_minimal"); assert.equal(body.api_key, "");
      const { api_key: _secret, original_channel_id: _original, ...channel } = structuredClone(body);
      state.channels.channels[1] = channel;
      if (state.dropUserOption) channel.options.temperature = 1;
      if (state.changeOtherChannel) state.channels.channels[0].headers["X-Retained"] = "overwritten";
      return structuredClone(state.channels);
    }
    if (path === "/api/settings") {
      if ((state.managed || state.localPrimary) && body.roles.primary_chat) {
        assert.deepEqual(Object.keys(body.roles), ["primary_chat"]);
        Object.assign(state.settings.roles, structuredClone(body.roles));
        return structuredClone(state.settings);
      }
      assert.deepEqual(Object.keys(body), ["roles"]); assert.deepEqual(Object.keys(body.roles), ["tts"]);
      if (state.rejectTtsSettings) throw Object.assign(new Error("owner_readback.request_rejected"), { httpObservation: {
        method: "POST", path, http_status: 400, code: "invalid_request", outcome: "rejected" } });
      Object.assign(state.settings.roles, structuredClone(body.roles));
      if (state.changeOtherRole) state.settings.roles.stt = null;
      return structuredClone(state.settings);
    }
    assert.equal(path, "/api/test/speech/synthesize"); assert.deepEqual(Object.keys(body), ["text"]);
    state.syntheses++;
    if (state.unknownSynthesis) throw new Error("owner_readback.transport_unknown_no_replay");
    return { attachment_id: `att_${String(state.syntheses).repeat(32)}`, file_name: `speech-${state.syntheses}.wav`, media_type: "audio",
      mime_type: "audio/wav", size_bytes: state.audio.length, content_url: `/api/test/attachments/att_${String(state.syntheses).repeat(32)}` };
  }, download: async (generated) => { state.downloads.push(generated.attachment_id); return state.audio; } };
  const options = { env: { [INSTALLED_CPU_SPEECH_ENV]: "1", [VOICE_TEST_CONFIG_ENV]: voiceConfigPath }, ports,
    readReference: async () => { state.referenceReads++; return state.audio; }, now: () => state.now += 20,
    observeWorker: async (pid) => {
      state.workerObservations.push(pid);
      assert.equal(state.syntheses, 2); assert.equal(state.downloads.length, 2);
      assert.equal(await readFile(preservationPath, "utf8"), preservationText);
      if (state.workerObservationFailure) throw new Error("private-worker-observer-error-not-recorded");
      return { pid: state.workerPidMismatch ? 9001 : pid,
        executable: state.wrongWorkerPath ? join(context.paths.installation, "runtime/beichen-sidecar/_internal/runtime/gpt-sovits-minimal/python-runtime/python.exe")
          : join(state.programRoot, "runtime/beichen-sidecar/_internal/runtime/gpt-sovits-minimal/python-runtime/python.exe"),
        creation_ticks_utc: state.numericWorkerTicks ? 133999999999999999 : "133999999999999999",
        command_line: "private-worker-command-line-not-recorded", environment: { token: "private-worker-environment-not-recorded" } };
    } };
  return { ...fixture, state, preservation, preservationPath, preservationText, options };
}

function managedNotebookReport(identity, workspaceId) {
  return { kind: "internal_release_managed_notebook_update", managed_source: { attempt_claim: { sha256: "a".repeat(64) } },
    raw_worker_derivation: { status: "verified_metadata_and_inventory_projection" }, counters: { notebook_commits: 0 },
    seals: { baseline_build: "d".repeat(64), candidate_build: "e".repeat(64) }, managed_registration: {
      initial_identity_count: 2, identity_count_after: 3, normal_formal_device: true, password_persisted: false,
      original_identity_relogin_claimed: false, person_id: identity.person_id, device_id: identity.device_id, workspace_id: workspaceId } };
}

async function managedNotebookFixture(t) {
  const f = await nativeOwnerFixture(t), { context, state, owner } = f;
  context.report = managedNotebookReport(context.identity, owner.workspace_id);
  const call = context.call;
  context.call = async (name, command, payload) => {
    const value = await call(name, command, payload);
    if (command === "desktop.version_maintenance") return { ...value,
      release: { build_id: state.target ? "e".repeat(64) : "d".repeat(64) },
      program_root: join(context.paths.installation, "releases", state.target ? "e".repeat(64) : "d".repeat(64)) };
    return value;
  };
  return { ...f, reopenTarget: async () => {
    f.reopen(); state.target = true;
    context.report.updated_process = await context.native.findOwnedProcess(join(context.paths.installation, "releases", "e".repeat(64), "yichen.exe"));
  } };
}

test("managed notebook owner uses one production document commit, exact revision/operation reads and newly authenticated scope without other seeds or chat", async (t) => {
  const f = await managedNotebookFixture(t);
  const before = await seedManagedUpdateNotebook(f.context);
  assert.equal(before.document.revision, 1); assert.equal(before.model_chat_calls, 0);
  await f.reopenTarget();
  const after = await readManagedUpdateNotebook(f.context);
  assert.equal(after.status, "passed"); assert.equal(after.new_auth_epoch, true);
  assert.equal(after.native_format_sha256, before.native_format_sha256); assert.deepEqual(after.document, before.document);
  assert.deepEqual(after.receipt, before.receipt); assert.equal(f.state.calls.filter((row) => row.command === "notebook.commit").length, 1);
  assert.equal(f.state.calls.filter((row) => row.command === "notebook.operation_get").length, 2);
  assert.ok(f.state.calls.every((row) => /^(?:identity\.auth_status|desktop\.version_maintenance|notebook\.(?:inspect|commit|get|operation_get))$/.test(row.command)));
  const intents = await readFile(join(f.context.paths.root, "native-persistent-owner-intents.jsonl"), "utf8");
  assert.ok(!intents.includes(f.state.epoch));
  await assert.rejects(seedManagedUpdateNotebook(f.context), /already_attempted_no_replay/);
  await assert.rejects(readManagedUpdateNotebook(f.context), /before_required_no_replay/);
});

test("managed notebook owner rejects actual content, original operation, epoch or identity drift and retains authorized target observations before comparison", async (t) => {
  for (const drift of ["content", "operation", "epoch", "identity"]) await t.test(drift, async (child) => {
    const f = await managedNotebookFixture(child), before = await seedManagedUpdateNotebook(f.context);
    await f.reopenTarget();
    if (drift === "content") f.state.documents.get(before.document.id).title = "changed persisted title";
    if (drift === "operation") f.state.operations.get(before.receipt.operation_id).receipt.revision = 2;
    if (drift === "epoch") f.state.epoch = "normal-epoch-before";
    if (drift === "identity") f.context.identity.person_id = "f".repeat(64);
    await assert.rejects(readManagedUpdateNotebook(f.context), /managed_notebook/);
    if (drift !== "identity") assert.ok(await readFile(join(f.context.paths.root, "managed-notebook-after-observed.json"), "utf8"));
    assert.equal(f.state.calls.filter((row) => row.command === "notebook.commit").length, 1);
  });
});

async function managedCpuFixture(t) {
  const f = await installedCpuSpeechFixture(t), { context, state } = f;
  state.managed = true; state.channels.channels[0].enabled = false; state.settings.roles.primary_chat = null;
  context.report = managedNotebookReport(context.identity, "d".repeat(32));
  context.report.seals.candidate_build = "d".repeat(64);
  context.report.updated_process = await context.native.findOwnedProcess(join(state.programRoot, "yichen.exe"));
  const call = context.call;
  context.call = async (name, command, payload) => {
    const value = await call(name, command, payload);
    return command === "desktop.version_maintenance" ? { ...value, release: { build_id: "d".repeat(64) } } : value;
  };
  const after = { kind: "internal_release_managed_notebook_readback", phase: "after_upgrade", status: "passed", same_new_identity: true,
    new_auth_epoch: true, original_operation_queried_not_replayed: true, source_build_id: "c".repeat(64), target_build_id: "d".repeat(64),
    normal_identity: { person_id: context.identity.person_id, device_id: context.identity.device_id, workspace_id: "d".repeat(32),
      process: context.report.updated_process, build_id: "d".repeat(64) } };
  context.report.managed_notebook = { after };
  await writeFile(join(context.paths.root, "managed-notebook-after.json"), JSON.stringify(after), { flag: "wx" });
  return f;
}

test("managed notebook CPU source remains typed, configures primary separately before TTS, uses shared two-synthesis proof and closes its zero-chat provider", async (t) => {
  const f = await managedCpuFixture(t), result = await runManagedNotebookCpuSpeech(f.context, f.options);
  assert.equal(result.kind, "installed_managed_notebook_cpu_speech_acceptance"); assert.equal(result.status, "passed");
  assert.equal(f.context.report.owner_readback, undefined); assert.equal(result.fresh_installation_source, undefined);
  assert.equal(result.preservation, undefined); assert.equal(result.worker_reuse.status, "verified");
  assert.equal(result.worker_process.status, "verified_installed_interpreter"); assert.equal(f.state.syntheses, 2);
  const roles = f.state.front.filter((row) => row.path === "/api/settings" && row.body).map((row) => Object.keys(row.body.roles));
  assert.deepEqual(roles, [["primary_chat"], ["tts"]]);
  assert.equal(f.context.report.managed_cpu_primary.provider_closed, true); assert.equal(f.context.report.managed_cpu_primary.model_requests, 0);
  assert.equal(f.context.report.managed_cpu_primary.provider_failed, false);
  await assert.rejects(runManagedNotebookCpuSpeech(f.context, f.options), /already_attempted_no_replay/);
});

test("managed notebook CPU source refuses absent notebook success before config and never retries a first unknown synthesis", async (t) => {
  const absent = await managedCpuFixture(t); absent.context.report.managed_notebook.after.status = "failed";
  await assert.rejects(runManagedNotebookCpuSpeech(absent.context, absent.options), /managed_notebook_cpu_source_required/);
  assert.equal(absent.state.front.length, 0);
  const unknown = await managedCpuFixture(t); unknown.state.unknownSynthesis = true;
  await assert.rejects(runManagedNotebookCpuSpeech(unknown.context, unknown.options), /cpu_speech_failed_no_replay/);
  assert.equal(unknown.state.syntheses, 1); assert.equal(unknown.context.report.managed_cpu_primary.provider_closed, true);
  await assert.rejects(runManagedNotebookCpuSpeech(unknown.context, unknown.options), /already_attempted_no_replay/);
});

test("managed notebook CPU source cannot pass when interpreter PID exists but engine reuse is not exposed", async (t) => {
  const f = await managedCpuFixture(t); f.state.omitWorkerReuse = true;
  await assert.rejects(runManagedNotebookCpuSpeech(f.context, f.options), /cpu_speech_failed_no_replay/);
  assert.equal(f.state.syntheses, 2);
  assert.equal(f.context.report.installed_cpu_speech.status, "failed");
  assert.equal(f.context.report.installed_cpu_speech.error_code, "owner_readback.managed_cpu_worker_reuse_not_exposed");
  assert.equal(f.context.report.managed_cpu_primary.provider_closed, true);
});

test("installed CPU speech is opt-in, requires the completed persisted preservation verdict, and rejects broad scope before writes", async (t) => {
  for (const option of [undefined, "", "0"]) {
    const result = await runOptionalInstalledCpuSpeech({}, null, { env: { [INSTALLED_CPU_SPEECH_ENV]: option, [VOICE_TEST_CONFIG_ENV]: "invalid.json" } });
    assert.deepEqual(result, { enabled: false, status: "not_requested" });
  }
  await assert.rejects(runOptionalInstalledCpuSpeech({}, null, { env: { [INSTALLED_CPU_SPEECH_ENV]: "true" } }), /option_invalid/);
  const fixture = await installedCpuSpeechFixture(t);
  const workspace = "C:/not-an-approved-speech-fixture", fixtureRoot = join(workspace, ".validation/fresh");
  const outside = { ...fixture.context, paths: { workspace, fixtureRoot, root: join(workspace, ".validation/readback"),
    installation: join(fixtureRoot, "installed-baseline"), data: join(fixtureRoot, "installed-baseline/data") } };
  await assert.rejects(runOptionalInstalledCpuSpeech(outside, fixture.preservation, fixture.options), /i_drive_fixture_required/);
  await assert.rejects(runOptionalInstalledCpuSpeech(fixture.context, { ...fixture.preservation, status: "failed" }, fixture.options), /preservation_first_required/);
  await assert.rejects(runOptionalInstalledCpuSpeech(fixture.context, fixture.preservation, {
    ...fixture.options, env: { [INSTALLED_CPU_SPEECH_ENV]: "1" },
  }), /voice_test_config_missing/);
  await writeFile(fixture.preservationPath, "changed receipt\n");
  await assert.rejects(runOptionalInstalledCpuSpeech(fixture.context, fixture.preservation, fixture.options), /preservation_receipt_changed/);
  assert.equal(fixture.state.front.length, 0); assert.equal(fixture.state.referenceReads, 0);
});

test("installed CPU speech performs two normal syntheses with correlated downloads, preserved other settings, PCM proof and worker reuse", async (t) => {
  const fixture = await installedCpuSpeechFixture(t), before = structuredClone(fixture.state);
  const result = await runOptionalInstalledCpuSpeech(fixture.context, fixture.preservation, fixture.options);
  assert.equal(result.status, "passed"); assert.equal(fixture.state.syntheses, 2); assert.equal(fixture.state.referenceReads, 1);
  assert.deepEqual(fixture.state.downloads, ["att_" + "1".repeat(32), "att_" + "2".repeat(32)]);
  assert.deepEqual(result.worker_reuse, { status: "verified", worker_pid: 9000, engine_loads: 1, requests: [1, 2] });
  assert.deepEqual(fixture.state.workerObservations, [9000]);
  assert.equal(result.worker_process.status, "verified_installed_interpreter"); assert.equal(result.worker_process.observation_attempts, 1);
  assert.equal(result.worker_process.observed.pid, 9000); assert.equal(result.worker_process.observed.creation_ticks_utc, "133999999999999999");
  assert.equal(result.worker_process.observed.executable, join(fixture.state.programRoot,
    "runtime/beichen-sidecar/_internal/runtime/gpt-sovits-minimal/python-runtime/python.exe"));
  assert.deepEqual(Object.keys(result.worker_process.observed).sort(), ["creation_ticks_utc", "executable", "pid"]);
  assert.equal(result.cpu_health_receipts_verified, true); assert.equal(result.prewarm_calls, 0); assert.equal(result.automatic_retries, 0);
  assert.equal(result.automatic_retries_scope, "verification_http_dispatch_only");
  assert.equal(result.product_internal_retry_policy_observed, false);
  assert.equal(result.timing_boundaries.native_frontend_http_timeout_ms, 120000);
  assert.equal(result.timing_boundaries.speech_service_default_timeout_ms, 45000);
  assert.equal(result.timing_boundaries.actual_instance_timeout_observed, false);
  const channel = fixture.state.channels.channels[1];
  assert.equal(channel.options.temperature, before.channels.channels[1].options.temperature);
  assert.equal(channel.options.speed, before.channels.channels[1].options.speed);
  assert.deepEqual(channel.options.references["retained-user-voice"], before.channels.channels[1].options.references["retained-user-voice"]);
  assert.equal(channel.options.references["official-base"].text, "Synthetic installed CPU reference transcript.");
  assert.deepEqual(channel.headers, before.channels.channels[1].headers); assert.deepEqual(channel.models[0].default_parameters, { speed: 1.23 });
  assert.deepEqual(fixture.state.settings.roles.primary_chat, before.settings.roles.primary_chat);
  assert.deepEqual(fixture.state.settings.roles.stt, before.settings.roles.stt);
  for (const attempt of result.attempts) {
    assert.equal(attempt.status, "passed"); assert.equal(attempt.synthesis_elapsed_ms, 20); assert.equal(attempt.download_elapsed_ms, 20);
    assert.equal(attempt.pcm.frames, 8); assert.ok(attempt.pcm.nonzero_samples > 0 && attempt.pcm.rms_normalized > 0);
    assert.deepEqual(await readFile(attempt.audio_artifact), fixture.state.audio);
  }
  assert.equal((await readFile(result.intents_artifact, "utf8")).trim().split("\n").length, 5);
  assert.equal((await readFile(result.receipt_artifact, "utf8")).includes("content_base64"), false);
  assert.equal((await readFile(result.receipt_artifact, "utf8")).includes("private-worker-"), false);
  assert.equal(await readFile(fixture.preservationPath, "utf8"), fixture.preservationText);
  await assert.rejects(runOptionalInstalledCpuSpeech(fixture.context, fixture.preservation, fixture.options), /already_attempted_no_replay/);
  assert.equal(fixture.state.syntheses, 2);
});

test("installed CPU speech failures remain explicit and frozen without changing the successful preservation receipt", async (t) => {
  for (const failure of ["unknownSynthesis", "dropUserOption", "changeOtherChannel", "changeOtherRole", "badReferenceHash", "gpuHealth", "changeWorker", "silent"]) {
    const fixture = await installedCpuSpeechFixture(t);
    if (failure === "silent") fixture.state.audio.fill(0, 44); else fixture.state[failure] = true;
    await assert.rejects(runOptionalInstalledCpuSpeech(fixture.context, fixture.preservation, fixture.options), /cpu_speech_failed_no_replay/);
    const result = fixture.context.report.installed_cpu_speech, count = fixture.state.front.length;
    assert.equal(result.status, "failed"); assert.equal(fixture.context.installedCpuSpeechPhase, "held_no_replay");
    assert.equal(fixture.context.report.owner_readback.after.status, "passed");
    assert.equal(await readFile(fixture.preservationPath, "utf8"), fixture.preservationText);
    assert.equal(JSON.parse(await readFile(result.receipt_artifact, "utf8")).status, "failed");
    if (failure === "unknownSynthesis") { assert.equal(fixture.state.syntheses, 1); assert.equal(result.attempts[0].synthesis_elapsed_ms, 20); }
    await assert.rejects(runOptionalInstalledCpuSpeech(fixture.context, fixture.preservation, fixture.options), /already_attempted_no_replay/);
    assert.equal(fixture.state.front.length, count);
  }
});

test("installed CPU speech refuses missing public worker PID instead of claiming a packaged interpreter", async (t) => {
  const fixture = await installedCpuSpeechFixture(t); fixture.state.omitHealth = true;
  await assert.rejects(runOptionalInstalledCpuSpeech(fixture.context, fixture.preservation, fixture.options), /cpu_speech_failed_no_replay/);
  const result = fixture.context.report.installed_cpu_speech;
  assert.equal(result.status, "failed"); assert.equal(result.cpu_health_receipts_verified, false);
  assert.deepEqual(result.worker_reuse, { status: "not_exposed", verified: false });
  assert.equal(result.attempts[0].health.available, false);
  assert.equal(result.worker_process.status, "failed"); assert.equal(result.worker_process.observation_attempts, 0);
  assert.equal(result.error_code, "owner_readback.cpu_speech_worker_pid_not_exposed");
  assert.deepEqual(fixture.state.workerObservations, []);
  assert.equal(await readFile(fixture.preservationPath, "utf8"), fixture.preservationText);
});

test("installed CPU worker proof refuses a wrong image, mismatched PID, unknown observation or non-string creation ticks without retry", async (t) => {
  for (const [mode, code] of [
    ["wrongWorkerPath", "cpu_speech_worker_not_packaged_python"], ["workerPidMismatch", "cpu_speech_worker_pid_mismatch"],
    ["workerObservationFailure", "cpu_speech_worker_observation_unknown"], ["numericWorkerTicks", "cpu_speech_worker_observation_invalid"],
    ["omitWorkerPid", "cpu_speech_worker_pid_not_exposed"],
  ]) {
    const fixture = await installedCpuSpeechFixture(t); fixture.state[mode] = true;
    await assert.rejects(runOptionalInstalledCpuSpeech(fixture.context, fixture.preservation, fixture.options), /cpu_speech_failed_no_replay/);
    const result = fixture.context.report.installed_cpu_speech;
    assert.equal(result.status, "failed"); assert.equal(result.worker_process.status, "failed");
    assert.equal(result.error_code, `owner_readback.${code}`);
    assert.equal(fixture.state.syntheses, 2); assert.equal(result.prewarm_calls, 0); assert.equal(result.automatic_retries, 0);
    assert.equal(fixture.state.workerObservations.length, mode === "omitWorkerPid" ? 0 : 1);
    assert.equal(await readFile(fixture.preservationPath, "utf8"), fixture.preservationText);
    assert.equal(fixture.context.report.owner_readback.after.status, "passed");
    assert.ok(!JSON.stringify(result).includes("private-worker-"));
    await assert.rejects(runOptionalInstalledCpuSpeech(fixture.context, fixture.preservation, fixture.options), /already_attempted_no_replay/);
    assert.equal(fixture.state.workerObservations.length, mode === "omitWorkerPid" ? 0 : 1);
  }
});

test("installed CPU worker PID observer uses one fixed bounded PID-only query and retains only finite public image fields", async () => {
  const hostPid = process.env.YICHEN_VERIFY_CPU_WORKER_PID;
  let queries = 0;
  const expected = { pid: 3210, executable: "I:\\synthetic\\python.exe", creation_ticks_utc: "133999999999999999" };
  const result = await observeInstalledCpuWorker(3210, { runFile: async (executable, args, options) => {
    queries++; assert.equal(executable, "pwsh.exe"); assert.deepEqual(args.slice(0, 3), ["-NoProfile", "-NonInteractive", "-Command"]);
    assert.match(args[3], /Get-Process -Id \$targetId -ErrorAction Stop/);
    assert.ok(!args[3].includes("3210") && !args[3].includes("CommandLine") && !args[3].includes("Get-CimInstance"));
    assert.equal(options.timeout, 15000); assert.equal(options.windowsHide, true); assert.equal(options.maxBuffer, 65536);
    assert.notEqual(options.env, process.env); assert.equal(options.env.YICHEN_VERIFY_CPU_WORKER_PID, "3210");
    return { stdout: JSON.stringify({ ...expected, command_line: "private-extra-field", environment: "private-extra-environment" }) };
  } });
  assert.deepEqual(result, expected); assert.equal(queries, 1); assert.equal(process.env.YICHEN_VERIFY_CPU_WORKER_PID, hostPid);
  for (const pid of [0, -1, 1.2, "3210", Number.MAX_SAFE_INTEGER + 1])
    await assert.rejects(observeInstalledCpuWorker(pid, { runFile: () => assert.fail("invalid PID must not query anything") }), /worker_pid_invalid/);
  await assert.rejects(observeInstalledCpuWorker(3210, { runFile: async () => { throw new Error("private-powershell-error"); } }),
    (error) => error.message === "owner_readback.cpu_speech_worker_observation_unknown");
  await assert.rejects(observeInstalledCpuWorker(3210, { runFile: async () => ({ stdout: "private-non-json-response" }) }),
    (error) => error.message === "owner_readback.cpu_speech_worker_observation_unknown");
});

test("installed CPU worker PID observer reads only this verifier Node process as a real fixed-script contract probe", async () => {
  const observed = await observeInstalledCpuWorker(process.pid);
  assert.equal(observed.pid, process.pid);
  assert.equal(observed.executable.toLowerCase(), process.execPath.toLowerCase());
  assert.match(observed.creation_ticks_utc, /^[0-9]+$/); assert.equal(typeof observed.creation_ticks_utc, "string");
  assert.deepEqual(Object.keys(observed).sort(), ["creation_ticks_utc", "executable", "pid"]);
});

test("installed CPU download accepts only the response-bound local attachment, refuses redirects and bounds streamed bytes", async (t) => {
  const audio = speechPcmWave(), id = "att_" + "a".repeat(32), token = "b".repeat(64);
  const generated = { attachment_id: id, file_name: "generated.wav", media_type: "audio", mime_type: "audio/wav",
    size_bytes: audio.length, content_url: `/api/test/attachments/${id}` };
  let calls = 0, mode = "valid";
  t.mock.method(globalThis, "fetch", async (url, options) => {
    calls++; assert.equal(String(url), `http://127.0.0.1:12345/api/test/attachments/${id}`);
    assert.equal(options.redirect, "error"); assert.equal(options.headers["X-Yichen-Embed-Token"], token);
    return new Response(mode === "overflow" ? Buffer.concat([audio, Buffer.from([1])]) : audio,
      { status: mode === "redirect" ? 302 : 200, headers: { "Content-Type": "audio/wav", ...(mode === "length" ? { "Content-Length": "99999999" } : {}) } });
  });
  assert.deepEqual(await downloadInstalledSpeechAttachment("http://127.0.0.1:12345/", token, generated), audio);
  for (const url of ["http://example.com/audio.wav", "//127.0.0.1:12345/api/test/attachments/" + id,
    "/api/test/attachments/att_" + "c".repeat(32), generated.content_url + "?path=elsewhere"]) {
    await assert.rejects(downloadInstalledSpeechAttachment("http://127.0.0.1:12345/", token, { ...generated, content_url: url }), /attachment_invalid/);
  }
  assert.equal(calls, 1);
  for (mode of ["overflow", "length", "redirect"]) await assert.rejects(
    downloadInstalledSpeechAttachment("http://127.0.0.1:12345/", token, generated), /download_(size_invalid|rejected)/);
});

test("installed CPU PCM proof rejects silence, truncation and wrong codec, layout or sample rate", () => {
  assert.equal(installedSpeechWaveMetrics(speechPcmWave()).sample_rate, 32000);
  for (const change of [(bytes) => bytes.fill(0, 44), (bytes) => bytes.writeUInt16LE(3, 20),
    (bytes) => bytes.writeUInt16LE(2, 22), (bytes) => bytes.writeUInt32LE(44100, 24), (bytes) => bytes.writeUInt16LE(8, 34),
    (bytes) => bytes.writeUInt32LE(999, 40)]) {
    const bytes = speechPcmWave(); change(bytes);
    assert.throws(() => installedSpeechWaveMetrics(bytes), /cpu_speech_wav_/);
  }
  assert.throws(() => installedSpeechWaveMetrics(speechPcmWave().subarray(0, 45)), /wav_invalid/);
});

async function freshCpuSpeechFixture(t) {
  const fixture = await installedCpuSpeechFixture(t), { context, state } = fixture;
  state.fresh = true; state.programRoot = context.paths.installation;
  state.channels.channels[0].enabled = false; state.settings.roles.primary_chat = null;
  delete context.report.owner_readback;
  context.report.registration = { initial_identity_count: 0, normal_formal_device: true };
  context.report.counters = { identity_creates: 1, app_starts: 1 };
  context.report.first_start_claim = { sha256: "a".repeat(64) };
  context.report.application_process = await context.native.findOwnedProcess(join(state.programRoot, "yichen.exe"));
  const originalCall = context.call;
  context.call = async (name, command, payload) => {
    const value = await originalCall(name, command, payload);
    return command === "desktop.version_maintenance" ? { ...value, release: { build_id: "d".repeat(64) } } : value;
  };
  const fresh = { kind: "internal_release_fresh_acceptance", status: "passed", application_starts: 0, old_data_inherited: false,
    installed_program: context.paths.installation, build_id: "d".repeat(64), manifest_sha256: "b".repeat(64), installer_sha256: "c".repeat(64) };
  const path = join(context.paths.root, "fresh-source.json"), bytes = Buffer.from(JSON.stringify(fresh));
  await writeFile(path, bytes, { flag: "wx" });
  return { ...fixture, reference: { path, sha256: createHash("sha256").update(bytes).digest("hex") } };
}

test("fresh installed CPU uses a real first-start source and the common execution without a fabricated after receipt or chat", async (t) => {
  const fixture = await freshCpuSpeechFixture(t);
  const result = await runFreshInstalledCpuSpeech(fixture.context, fixture.reference, fixture.options);
  assert.equal(result.kind, "installed_fresh_cpu_speech_acceptance"); assert.equal(result.status, "passed");
  assert(!Object.hasOwn(result, "preservation")); assert(!Object.hasOwn(fixture.context.report, "owner_readback"));
  assert.equal(result.fresh_installation_source.independent_of_original_upgrade_instance, true);
  assert.equal(fixture.state.syntheses, 2); assert.equal(fixture.state.referenceReads, 1);
  assert.equal(fixture.state.settings.roles.primary_chat, null);
  assert.deepEqual(fixture.state.workerObservations, [9000]);
  assert.deepEqual(fixture.state.front.filter((row) => row.body !== undefined).map((row) => row.path),
    ["/api/llm/sovits/references/import", "/api/llm/channels", "/api/settings", "/api/test/speech/synthesize", "/api/test/speech/synthesize"]);
  await assert.rejects(runFreshInstalledCpuSpeech(fixture.context, fixture.reference, fixture.options), /already_attempted_no_replay/);
});

test("explicit fresh CPU prepares its own primary in a separate save before TTS and retains typed source, strict worker reuse and zero chat", async (t) => {
  const f = await freshCpuSpeechFixture(t); f.state.localPrimary = true;
  const result = await runFreshInstalledCpuSpeech(f.context, f.reference, { ...f.options, preparePrimary: true });
  assert.equal(result.kind, "installed_fresh_cpu_speech_acceptance"); assert.equal(result.status, "passed");
  assert.equal(result.managed_notebook_source, undefined); assert.equal(result.preservation, undefined);
  assert.deepEqual(f.state.front.filter((row) => row.path === "/api/settings" && row.body).map((row) => Object.keys(row.body.roles)), [["primary_chat"], ["tts"]]);
  assert.equal(result.worker_reuse.status, "verified"); assert.equal(result.worker_process.status, "verified_installed_interpreter");
  assert.equal(f.context.report.fresh_cpu_primary.provider_closed, true); assert.equal(f.context.report.fresh_cpu_primary.model_requests, 0);
  assert.equal(f.context.report.fresh_cpu_primary.separate_primary_save_before_tts, true);
});

test("explicit fresh CPU refuses missing voice config before creating its local primary", async (t) => {
  const f = await freshCpuSpeechFixture(t);
  await assert.rejects(runFreshInstalledCpuSpeech(f.context, f.reference, { ...f.options, preparePrimary: true, env: {} }), /voice_test_config_missing/);
  assert.deepEqual(f.state.front, []); assert.equal(f.state.referenceReads, 0);
  assert.equal(f.context.report.fresh_cpu_primary, undefined);
});

test("explicit fresh CPU rejects a different current process before config and never replays unknown synthesis after primary setup", async (t) => {
  const changed = await freshCpuSpeechFixture(t); changed.state.localPrimary = true; changed.context.report.application_process.pid++;
  await assert.rejects(runFreshInstalledCpuSpeech(changed.context, changed.reference, { ...changed.options, preparePrimary: true }), /fresh_process_changed/);
  assert.equal(changed.state.front.length, 0);
  const f = await freshCpuSpeechFixture(t); f.state.localPrimary = true; f.state.unknownSynthesis = true;
  await assert.rejects(runFreshInstalledCpuSpeech(f.context, f.reference, { ...f.options, preparePrimary: true }), /cpu_speech_failed_no_replay/);
  assert.equal(f.state.syntheses, 1); assert.equal(f.context.report.fresh_cpu_primary.provider_closed, true);
  await assert.rejects(runFreshInstalledCpuSpeech(f.context, f.reference, { ...f.options, preparePrimary: true }), /already_attempted_no_replay/);
});

test("fresh installed CPU rejects stale or non-first identities before writes and never retries an unknown synthesis", async (t) => {
  for (const mode of ["stale", "existing-owner", "unknown"]) {
    const fixture = await freshCpuSpeechFixture(t);
    if (mode === "stale") fixture.reference.sha256 = "0".repeat(64);
    if (mode === "existing-owner") fixture.context.report.registration.initial_identity_count = 1;
    if (mode === "unknown") fixture.state.unknownSynthesis = true;
    await assert.rejects(runFreshInstalledCpuSpeech(fixture.context, fixture.reference, fixture.options));
    assert.equal(fixture.state.syntheses, mode === "unknown" ? 1 : 0);
    assert(!Object.hasOwn(fixture.context.report, "owner_readback"));
    if (mode !== "unknown") assert.equal(fixture.state.front.length, 0);
    else await assert.rejects(runFreshInstalledCpuSpeech(fixture.context, fixture.reference, fixture.options), /already_attempted_no_replay/);
  }
});

test("prepared fresh CPU completes only the known rejected role precondition without reimporting or rewriting its speech channel", async (t) => {
  const f = await freshCpuSpeechFixture(t); f.state.rejectTtsSettings = true;
  await assert.rejects(runFreshInstalledCpuSpeech(f.context, f.reference, f.options));
  const source = f.context.report.installed_cpu_speech, bytes = await readFile(source.receipt_artifact);
  assert.equal(source.attempts.length, 0); assert.equal(f.state.referenceReads, 1);
  const preparedAt = f.state.front.length;
  f.state.rejectTtsSettings = false;
  const id = "internal_cpu_settings_" + "a".repeat(24);
  Object.assign(f.state.channels.channels[0], { channel_id: id, enabled: true });
  f.state.settings.roles.primary_chat = { enabled: true, channel_id: id, model_id: MODEL };
  const rolesBefore = structuredClone(f.state.settings.roles);
  f.state.settings.roles.tts = { enabled: true, channel_id: "gpt_sovits_minimal", model_id: "gpt_sovits_minimal_v2proplus" };
  const root = join(f.context.paths.root, "completion"); await mkdir(root);
  const context = { ...f.context, installedCpuSpeechPhase: undefined, paths: { ...f.context.paths, root }, report: {
    registration: { ...f.context.report.registration, identity: source.owner }, application_process: f.context.report.application_process } };
  const reference = { path: source.receipt_artifact, sha256: createHash("sha256").update(bytes).digest("hex") };
  const result = await completeFreshCpuAfterRolePrecondition(context, reference, {
    requested_channel_and_other_channel_values_verified: true, only_tts_role_changed: true,
    roles_before: rolesBefore, roles_after: structuredClone(f.state.settings.roles) }, { ...f.options, env: {} });
  assert.equal(result.status, "passed"); assert.equal(f.state.syntheses, 2); assert.equal(f.state.referenceReads, 1);
  assert.deepEqual(f.state.front.slice(preparedAt).filter((row) => row.body !== undefined).map((row) => row.path),
    ["/api/test/speech/synthesize", "/api/test/speech/synthesize"]);
  assert.deepEqual(await readFile(source.receipt_artifact), bytes);
  assert.equal(f.context.installedCpuSpeechPhase, "held_no_replay");
  await assert.rejects(completeFreshCpuAfterRolePrecondition(context, reference, {}, f.options), /source_invalid/);
});
