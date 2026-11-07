import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtemp, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { dirname, join, resolve, sep } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { assertCpuDefaultTemplateCatalog, assertOnlyLocalChannel, cpuDefaultTemplateProjection,
  executeCpuWithLocalPrimary, MODEL, readInstalledCpuDefaultTemplates, VOICE_TEST_CONFIG_ENV } from "./internal-release-owner-readback.mjs";
import { continueOnOriginalProcess, KNOWN, validateKnownSource } from "./resume-fresh-cpu-default-templates-20261104.mjs";

const workspace = fileURLToPath(new URL("../../", import.meta.url));
const digest = (bytes) => createHash("sha256").update(bytes).digest("hex");
const raw = JSON.parse(await readFile(join(workspace, "core/llm_core/config/channels.json")));
const defaults = cpuDefaultTemplateProjection(raw);
function snapshot(addFixture = false) {
  const channels = defaults.channels.map((row) => ({ ...structuredClone(row), api_key_present: false, credential_ref_present: false,
    credential_ready: row.auth_kind === "none", credential_source: "none" }));
  if (addFixture) channels.push({ channel_id: "internal_fresh_cpu_" + "a".repeat(24), provider_id: "synthetic_internal_owner",
    adapter: "openai", channel_role: "chat", enabled: true, auth_kind: "bearer", base_url: "http://127.0.0.1:12345/v1",
    max_concurrent: 1, headers: {}, options: {}, api_key_present: true, credential_ref_present: false, credential_ready: true,
    credential_source: "direct_api_key", models: [{ model_id: MODEL, provider_model: MODEL, operations: ["chat"] }] });
  return { channels, routes: channels.flatMap((channel) => channel.models.map((model) => ({ channel_id: channel.channel_id,
    model_id: model.model_id, provider_model: model.provider_model, enabled: channel.enabled, credential_ready: channel.credential_ready,
    credential_source: channel.credential_source, selectable: channel.enabled && channel.credential_ready, activatable: channel.credential_ready,
    unavailable_reason: !channel.credential_ready ? "credential_missing" : channel.enabled ? null : "channel_disabled" }))) };
}
async function temp(t) {
  const root = await mkdtemp(join(workspace, ".validation/cpu-default-caller-unit-"));
  t.after(async () => { assert.ok(resolve(root).startsWith(resolve(workspace, ".validation") + sep)); await rm(root, { recursive: true }); });
  return root;
}

test("fresh-only guard recognizes exact uncredentialed default availability without loosening the old global guard", () => {
  const catalog = snapshot();
  assert.ok(catalog.channels.some((channel) => channel.enabled && channel.auth_kind === "bearer"));
  assert.throws(() => assertOnlyLocalChannel(catalog), /preexisting_enabled_model_channel_refused/);
  const guard = assertCpuDefaultTemplateCatalog(catalog, defaults);
  assert.equal(guard.routable_external_models, 0); assert.equal(guard.default_configuration_exact, true);
  const withFixture = snapshot(true), local = withFixture.channels.at(-1);
  const prepared = assertCpuDefaultTemplateCatalog(withFixture, defaults, local);
  assert.equal(prepared.enabled_channel_count, withFixture.channels.filter((row) => row.enabled).length);
  assert.equal(prepared.owned_enabled_channel_count, 1);
});

test("default guard refuses credentials, custom definitions, missing metadata and selectable external routes", () => {
  for (const mutate of [
    (c) => { c.channels.find((row) => row.channel_id === "deepseek").api_key_present = true; },
    (c) => { c.channels[0].credential_ref = "env:UNUSED_TEST_CREDENTIAL"; },
    (c) => { c.channels[0].headers = { "X-Custom": "custom-configuration" }; },
    (c) => { c.channels[0].options.num_threads = 7; },
    (c) => { c.channels[0].models[0].provider_model = "custom-model"; },
    (c) => { delete c.channels[0].credential_ready; },
    (c) => { c.routes.find((row) => row.channel_id === "deepseek").selectable = true; },
    (c) => { c.routes.pop(); },
    (c) => { c.channels.push({ ...c.channels[0], channel_id: "disabled_user_owned", enabled: false }); },
  ]) { const catalog = snapshot(); mutate(catalog); assert.throws(() => assertCpuDefaultTemplateCatalog(catalog, defaults)); }
  const catalog = snapshot(true), local = catalog.channels.at(-1); local.credential_ready = false;
  assert.throws(() => assertCpuDefaultTemplateCatalog(catalog, defaults, local), /fixture_credential_binding_invalid/);
});

test("default allowance is bound to the installed manifest and exact default payload, never identity config", async (t) => {
  const root = await temp(t), path = join(root, "runtime/beichen-sidecar/_internal/core/llm_core/config/channels.json");
  await mkdir(dirname(path), { recursive: true });
  const bytes = Buffer.from(JSON.stringify(raw)); await writeFile(path, bytes);
  const manifest = Buffer.from(JSON.stringify({ build_id: "a".repeat(64), program_files: [{
    path: "runtime/beichen-sidecar/_internal/core/llm_core/config/channels.json", size_bytes: bytes.length, sha256: digest(bytes) }] }));
  await writeFile(join(root, "yichen-release-manifest.json"), manifest);
  const source = { build_id: "a".repeat(64), manifest_sha256: digest(manifest) }, context = { paths: { installation: root } };
  const readback = await readInstalledCpuDefaultTemplates(context, source);
  assert.deepEqual(readback.channels, defaults.channels);
  await assert.rejects(readInstalledCpuDefaultTemplates(context, { ...source, manifest_sha256: "f".repeat(64) }), /manifest_changed/);
  await writeFile(path, Buffer.concat([bytes, Buffer.from(" ")]));
  await assert.rejects(readInstalledCpuDefaultTemplates(context, source), /payload_changed/);
});

test("a configured primary or credential is refused before any provider/settings/speech POST", async (t) => {
  for (const mode of ["primary", "credential"]) {
    const root = await temp(t); let writes = 0;
    const voiceConfig = join(root, "voice.json");
    await writeFile(voiceConfig, JSON.stringify({ schema_version: 1, reference_text: "Synthetic CPU guard fixture.",
      inputs: [{ slot: "reference", name: "fixture.wav", path: join(root, "fixture.wav"), bytes: 52 }] }), { flag: "wx" });
    const catalog = snapshot(); if (mode === "credential") catalog.channels[0].api_key_present = true;
    const context = { paths: { root }, report: {} };
    await assert.rejects(executeCpuWithLocalPrimary(context, { fresh_installation_source: {} }, { allowDefaultTemplates: true,
      env: { [VOICE_TEST_CONFIG_ENV]: voiceConfig },
      readDefaultTemplates: async () => defaults, ports: { front: async (path, body) => {
        if (body !== undefined) { writes++; throw new Error("test.forbidden_write"); }
        return path === "/api/llm/channels" ? catalog : { roles: { primary_chat: mode === "primary" ? { channel_id: "existing" } : null } };
      } } }, { fresh: true }));
    assert.equal(writes, 0); assert.equal(context.report.fresh_cpu_primary.model_requests, 0);
    assert.equal(context.report.fresh_cpu_primary.provider_closed, true);
  }
});

const original = JSON.parse(await readFile(KNOWN.source.path));
test("continuation accepts only the exact known zero-write precondition refusal and original identity/process", () => {
  assert.equal(validateKnownSource(original), original);
  for (const mutate of [
    (r) => { r.failure.code = "owner_readback.transport_unknown_no_replay"; },
    (r) => { r.owner_http_commands.push({ method: "POST", path: "/api/settings", outcome: "rejected", http_status: 400 }); },
    (r) => { r.counters.business_retries = 1; },
    (r) => { r.application_process.creation_ticks_utc = "1"; },
    (r) => { r.registration.identity.person_id = "f".repeat(64); },
    (r) => { r.fresh_cpu_primary.model_requests = 1; },
    (r) => { r.fresh_cpu_primary.provider_closed = false; },
    (r) => { r.installed_cpu_speech = { attempts: [] }; },
    (r) => { r.commands[0].outcome = "unknown"; },
  ]) { const candidate = structuredClone(original); mutate(candidate); assert.throws(() => validateKnownSource(candidate)); }
});

function liveFixture(mode = "success") {
  const installation = dirname(KNOWN.process.executable), fresh = { installation, data: join(installation, "data") };
  const report = { commands: [], owner_http_commands: [], continuation_counters: { app_starts: 0, identity_creates: 0, normal_exit_dispatches: 0 } };
  const context = { inspection: { source: structuredClone(original), fresh }, root: "inert-unit-evidence-not-written", report, persist: async () => {} };
  let connections = 0, cpu = 0, exits = 0;
  const peer = { page: { evaluate: async () => ({ kind: "observed", visible: false }) } };
  const nativeApi = {
    findOwnedProcess: async () => ({ ...KNOWN.process, ...(mode === "process" ? { creation_ticks_utc: "1" } : {}) }),
    connectNative: async (port, _report, child, url) => { connections++; assert.equal(port, KNOWN.debug_port); assert.equal(child, null); assert.equal(url, "http://tauri.localhost/"); return peer; },
    invoke: async (_peer, name) => name === "identity_auth_status" ? { phase: "authenticated", session_kind: "formal_device",
      person_id: mode === "identity" ? "f".repeat(64) : KNOWN.identity.person_id, device_id: KNOWN.identity.device_id,
      personal_workspace_id: KNOWN.identity.workspace_id } : { release: { build_id: KNOWN.target.build_id }, pending: null,
      program_root: installation, installation_root: installation, data_root: mode === "data" ? "I:/wrong" : fresh.data },
    normalExit: async (observedPeer, root, _label, process, before) => { exits++; assert.equal(observedPeer, peer);
      assert.equal(root, context.root); assert.deepEqual(process, KNOWN.process); await before();
      report.natural_exit = { status: "exited", natural_exit_code: 0 }; report.exit_acknowledgement = { kind: "acknowledged", accepted: true }; },
  };
  // This mock checks orchestration only; no fake receipt is written or claimed as live CPU evidence.
  const ownerApi = { runFreshInstalledCpuSpeech: async (owner, reference, options) => {
    cpu++; assert.deepEqual(options, { preparePrimary: true, allowDefaultTemplates: true }); assert.deepEqual(reference, original.fresh);
    assert.equal(owner.report.counters.app_starts, 1); assert.equal(owner.report.original_lifecycle_counters_from_immutable_source_not_new_actions, true);
    assert.equal(report.continuation_counters.app_starts, 0);
    if (mode === "unknown") throw new Error("owner_readback.cpu_speech_failed_no_replay");
    owner.report.installed_cpu_speech = { status: "passed" }; owner.report.fresh_cpu_primary = { provider_closed: true, model_requests: 0 };
  } };
  return { context, nativeApi, ownerApi, counts: () => ({ connections, cpu, exits }) };
}

test("continuation checks original process/auth/build/Data before the unissued CPU phase and exits only that process normally", async () => {
  for (const mode of ["process", "identity", "data"]) {
    const f = liveFixture(mode); await assert.rejects(continueOnOriginalProcess(f.context, f));
    assert.equal(f.counts().cpu, 0); assert.equal(f.counts().exits, 0); if (mode === "process") assert.equal(f.counts().connections, 0);
  }
  const f = liveFixture(); await continueOnOriginalProcess(f.context, f);
  assert.deepEqual(f.counts(), { connections: 1, cpu: 1, exits: 1 }); assert.equal(f.context.report.status, "passed_scoped_cpu_and_natural_exit");
  assert.equal(f.context.report.full_fresh_acceptance_claimed, false);
});

test("unknown CPU outcome cannot dispatch automatic exit, reconstruct identity or replay a submitted task", async () => {
  const f = liveFixture("unknown"); await assert.rejects(continueOnOriginalProcess(f.context, f), /failed_no_replay/);
  assert.deepEqual(f.counts(), { connections: 1, cpu: 1, exits: 0 });
  assert.equal(f.context.report.continuation_counters.app_starts, 0); assert.equal(f.context.report.continuation_counters.identity_creates, 0);
});
