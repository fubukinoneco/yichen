import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtemp, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { join, resolve, sep } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { assertCpuDefaultTemplateCatalog, assertSavedOwnerConfiguration, assertUpgradeDefaultTemplateCatalog,
  cpuDefaultTemplateProjection, installedCpuChannelDigest, installedCpuUpgradePolicy, INSTALLED_CPU_SPEECH_ENV,
  MODEL, normalizeUpgradeDefaultAvailability, runOptionalInstalledCpuSpeech, VOICE_TEST_CONFIG_ENV } from "./internal-release-owner-readback.mjs";

const workspace = fileURLToPath(new URL("../../", import.meta.url));
const defaults = cpuDefaultTemplateProjection(JSON.parse(await readFile(join(workspace, "core/llm_core/config/channels.json"))));
const own = { channel_id: "internal_owner_" + "a".repeat(24), base_url: "http://127.0.0.1:12345/v1" };
const digest = (value) => createHash("sha256").update(typeof value === "string" ? value : JSON.stringify(value)).digest("hex");
const roles = (primary = true) => ({ primary_chat: primary ? { enabled: true, channel_id: own.channel_id, model_id: MODEL } : null,
  vision: null, embedding: null, rerank: null, stt: { enabled: false, channel_id: "local_stt", model_id: "sensevoice_zh_int8" },
  tts: { enabled: false, channel_id: "local_tts", model_id: "vits_aishell3_zh_int8" } });

function catalog(projected = true) {
  const channels = structuredClone(projected ? defaults.channels : defaults.original_channels).map((channel) => ({ ...channel,
    api_key_present: false, credential_ref_present: false, credential_ready: channel.auth_kind === "none", credential_source: "none" }));
  channels.push({ ...own, provider_id: "synthetic_internal_owner", adapter: "openai", channel_role: "chat", enabled: true,
    auth_kind: "bearer", max_concurrent: 1, headers: {}, options: { api_variant: "openai_chat_completions" },
    models: [{ model_id: MODEL, provider_model: MODEL, operations: ["chat"], capabilities: ["tool_calling"], default_parameters: {} }],
    api_key_present: true, credential_ref_present: false, credential_ready: true, credential_source: "direct_api_key" });
  return { channels, routes: channels.flatMap((channel) => channel.models.map((model) => ({
    channel_id: channel.channel_id, provider_id: channel.provider_id, adapter: channel.adapter, channel_role: channel.channel_role,
    enabled: channel.enabled, max_concurrent: channel.max_concurrent, credential_ready: channel.credential_ready,
    credential_source: channel.credential_source, activatable: channel.credential_ready, selectable: channel.enabled && channel.credential_ready,
    unavailable_reason: channel.enabled && channel.credential_ready ? null : !channel.credential_ready ? "credential_missing" : "channel_disabled",
    model_id: model.model_id, provider_model: model.provider_model, operations: [...model.operations].sort(),
    capabilities: [...model.capabilities].sort(), default_parameters: model.default_parameters }))) };
}

function savedSnapshot(projected, identity) {
  const channels = Object.fromEntries(catalog(projected).channels.map((row) => {
    const { credential_ready: _ready, credential_source: _source, ...saved } = row;
    return [row.channel_id, saved];
  }));
  const tables = Object.fromEntries(["formal_memory", "event_records", "cognition_records", "temporary_knowledge", "relationship_records",
    "social_organizations", "weekly_journals", "monthly_journals", "yearly_journals", "relationship_person_edges",
    "relationship_account_bindings", "social_organization_memberships", "restore_row_errors"].map((dataset) =>
    [dataset, { complete_public_listing: true, records: {} }]));
  return { owner: { ...identity, workspace_id: "c".repeat(32) }, beichen: { channels, roles: roles() },
    persona: { persona: { ai_name: "synthetic-owner" }, appearance: {}, basic_persona_revision: 1, time: { now: "2026-11-04T00:00:00Z" } },
    module01: { revision: 1 }, workbench: { schema_version: "2.0", catalog_revision: 1, channels: {} },
    sequence: { registered_protocols: {}, registered_groups: {}, nongenerated_interface_cards: {} },
    meme_fixture: { id: "synthetic", name: "synthetic", enabled: true },
    meme_library: { revision: 2, categories: { synthetic: { id: "synthetic", name: "synthetic", enabled: true },
      default: { id: "default", name: "\u9ed8\u8ba4", enabled: true } }, tags: {}, items: [], command_profile: {} }, tables };
}

function policyFixture() {
  const identity = { person_id: "a".repeat(64), device_id: "b".repeat(32) };
  const sources = Object.fromEntries(["before", "after"].map((side, index) => [side, { ...structuredClone(defaults), side,
    source: { path: `inert-${side}-default-metadata-only`, sha256: "e".repeat(64), build_id: String(index + 1).repeat(64),
      manifest_sha256: String(index + 3).repeat(64) } }]));
  const baseline = savedSnapshot(false, identity), readback = savedSnapshot(true, identity);
  const availability = normalizeUpgradeDefaultAvailability(baseline, readback, sources.before, sources.after);
  const comparison = assertSavedOwnerConfiguration(baseline, availability.comparison);
  const context = { identity, report: { seals: { baseline_build: sources.before.source.build_id,
    baseline_manifest_sha256: sources.before.source.manifest_sha256, candidate_build: sources.after.source.build_id,
    candidate_manifest_sha256: sources.after.source.manifest_sha256 }, owner_readback: { before: { kind: "internal_release_owner_readback",
      phase: "before_upgrade", status: "passed", auth_mode: "normal", state: "seed_completed",
      saved_user_configuration: { snapshot_sha256: digest(baseline) } } } },
    ownerState: { identity: structuredClone(identity), phase: "readback_completed", savedConfigurationPhase: "seed_completed",
      sealedDefaultTemplates: sources, savedOwnerConfiguration: baseline, readbackSavedOwnerConfiguration: readback,
      localChannel: structuredClone(own), binding: { channel_id: own.channel_id, model_id: MODEL }, originalModelRoles: roles(false) } };
  const preservation = { kind: "internal_release_owner_readback", phase: "after_upgrade", status: "passed", state: "readback_completed",
    auth_mode: "normal", same_person_device_and_data_root: true, conversation: { acknowledged: true },
    persona_runtime_observation: comparison.persona_runtime_observation, derived_account_binding_refreshes: comparison.derived_account_binding_refreshes,
    saved_user_configuration: { status: "passed", original_public_values_unchanged: availability.changes.length === 0,
      user_configuration_preserved: true, public_values_equal_except_proved_default_availability: true,
      baseline_snapshot_sha256: digest(baseline), snapshot_sha256: digest(readback), default_availability_projection_changes: availability.changes } };
  return { context, preservation };
}

test("CPU preservation accepts only the private double-sealed proof while retaining the truthful public-value difference", () => {
  const { context, preservation } = policyFixture(), original = JSON.stringify(preservation);
  assert.equal(preservation.saved_user_configuration.original_public_values_unchanged, false);
  const policy = installedCpuUpgradePolicy(context, preservation);
  assert.deepEqual(policy.cpuOwnedPrimary, own); assert.equal(policy.cpuDefaultTemplates.side, "after");
  assert.equal(JSON.stringify(preservation), original);
  assert.deepEqual(installedCpuUpgradePolicy({}, { saved_user_configuration: { original_public_values_unchanged: true } }), {});
  assert.throws(() => installedCpuUpgradePolicy({}, preservation), /private_preservation_proof_required/);
});

test("CPU preservation refuses real user configuration drift, forged differences, changed source pins or another primary", () => {
  for (const change of [
    (c) => { c.ownerState.readbackSavedOwnerConfiguration.beichen.channels.local_stt.options.num_threads = 9; },
    (c) => { c.ownerState.readbackSavedOwnerConfiguration.persona.persona.ai_name = "changed-user-name"; },
    (_c, p) => { p.saved_user_configuration.default_availability_projection_changes.pop(); },
    (_c, p) => { p.saved_user_configuration.original_public_values_unchanged = true; },
    (_c, p) => { p.saved_user_configuration.user_configuration_preserved = false; },
    (c) => { c.report.seals.baseline_manifest_sha256 = "f".repeat(64); },
    (c) => { c.ownerState.sealedDefaultTemplates.after.source.build_id = "f".repeat(64); },
    (c) => { c.ownerState.localChannel.channel_id = "internal_owner_" + "f".repeat(24); },
    (c) => { c.ownerState.identity.device_id = "f".repeat(32); },
    (c) => { c.ownerState.phase = "held_no_replay"; },
  ]) { const { context, preservation } = policyFixture(); change(context, preservation); assert.throws(() => installedCpuUpgradePolicy(context, preservation)); }
});

test("committed same-ID loopback rebind keeps the original double-sealed preservation proof for the actual CPU guard", () => {
  const { context, preservation } = policyFixture(), state = context.ownerState;
  const retained = JSON.stringify({ before: state.savedOwnerConfiguration, after: state.readbackSavedOwnerConfiguration });
  state.localChannel.base_url = "http://127.0.0.1:23456/v1";
  const policy = installedCpuUpgradePolicy(context, preservation);
  assert.equal(policy.cpuOwnedPrimary.base_url, state.localChannel.base_url);
  const current = catalog(); current.channels.at(-1).base_url = state.localChannel.base_url;
  assertUpgradeDefaultTemplateCatalog(current, policy.cpuDefaultTemplates, policy.cpuOwnedPrimary);
  assert.equal(JSON.stringify({ before: state.savedOwnerConfiguration, after: state.readbackSavedOwnerConfiguration }), retained);
  for (const drift of ["custom", "enabled", "source", "primary"]) {
    const v = structuredClone(current), c = structuredClone(context), p = structuredClone(preservation);
    if (drift === "custom") v.channels.push({ ...v.channels.at(-1), channel_id: "user-extra-channel", enabled: false });
    if (drift === "enabled") v.channels.find((row) => !row.enabled).enabled = true;
    if (drift === "source") c.ownerState.sealedDefaultTemplates.after.source.manifest_sha256 = "0".repeat(64);
    if (drift === "primary") c.ownerState.localChannel.channel_id = "internal_owner_" + "f".repeat(24);
    assert.throws(() => { const strict = installedCpuUpgradePolicy(c, p);
      assertUpgradeDefaultTemplateCatalog(v, strict.cpuDefaultTemplates, strict.cpuOwnedPrimary); });
  }
});

test("CPU baseline keeps actual readback roles only after proving their unconfigured disabled-default projection", () => {
  const { context, preservation } = policyFixture(), state = context.ownerState;
  for (const side of ["before", "after"]) {
    const source = state.sealedDefaultTemplates[side];
    source.role_storage = { absent: true, path: join(workspace, ".validation/inert-data/native_frontend.json"),
      ...context.identity, build_id: source.source.build_id };
  }
  for (const role of ["tts", "stt"]) { state.savedOwnerConfiguration.beichen.roles[role] = null; state.originalModelRoles[role] = null; }
  const beforeHash = digest(state.savedOwnerConfiguration);
  context.report.owner_readback.before.saved_user_configuration.snapshot_sha256 = beforeHash;
  const availability = normalizeUpgradeDefaultAvailability(state.savedOwnerConfiguration, state.readbackSavedOwnerConfiguration,
    state.sealedDefaultTemplates.before, state.sealedDefaultTemplates.after);
  preservation.saved_user_configuration.baseline_snapshot_sha256 = beforeHash;
  preservation.saved_user_configuration.default_availability_projection_changes = availability.changes;
  const policy = installedCpuUpgradePolicy(context, preservation);
  assert.deepEqual(policy.cpuOriginalModelRoles, state.readbackSavedOwnerConfiguration.beichen.roles);
  assert.equal(policy.cpuOriginalModelRoles.tts.enabled, false);
  state.sealedDefaultTemplates.before.role_storage.absent = false;
  assert.throws(() => installedCpuUpgradePolicy(context, preservation));
});

test("readonly voice binary modes are typed module metadata, excluded from saved user configuration on both guards", () => {
  for (const modes of [null, ["cpu_fp32"], ["cpu_fp32", "gpu_fp32", "gpu_fp16"]]) {
    const value = catalog(), channel = value.channels.find((row) => row.channel_id === "gpt_sovits_minimal");
    const before = installedCpuChannelDigest(channel); channel.local_runtime_binary_modes = modes;
    assert.equal(installedCpuChannelDigest(channel), before);
    assertUpgradeDefaultTemplateCatalog(value, defaults, own); assertCpuDefaultTemplateCatalog(value, defaults, own);
  }
  for (const change of [
    (c) => { c.channels[0].local_runtime_binary_modes = ["cpu_fp32"]; },
    (c) => { c.channels.find((row) => row.channel_id === "gpt_sovits_minimal").local_runtime_binary_modes = []; },
    (c) => { c.channels.find((row) => row.channel_id === "gpt_sovits_minimal").local_runtime_binary_modes = ["gpu_unknown"]; },
    (c) => { c.channels.find((row) => row.channel_id === "gpt_sovits_minimal").local_runtime_binary_modes = ["cpu_fp32", "cpu_fp32"]; },
    (c) => { c.channels.find((row) => row.channel_id === "gpt_sovits_minimal").unknown_readonly_capability = true; },
  ]) { const value = catalog(); change(value); assert.throws(() => assertUpgradeDefaultTemplateCatalog(value, defaults, own));
    assert.throws(() => assertCpuDefaultTemplateCatalog(value, defaults, own)); }
});

test("normal CPU caller reuses the exact target guard before any speech write and never derives ownership from current endpoint", async (t) => {
  for (const drift of [null, "endpoint", "role", "credentials", "process"]) {
    const { context, preservation } = policyFixture(), root = await mkdtemp(join(workspace, ".validation/upgrade-cpu-policy-unit-"));
    t.after(async () => { assert.ok(resolve(root).startsWith(resolve(workspace, ".validation") + sep)); await rm(root, { recursive: true }); });
    const fixtureRoot = join(root, "fixture"), installation = join(fixtureRoot, "installed-baseline"), evidence = join(root, "evidence");
    await mkdir(evidence); context.paths = { workspace, fixtureRoot, installation, data: join(installation, "data"), root: evidence };
    context.report.updated_process = { pid: 42, creation_ticks_utc: "123456789", executable: join(installation, "yichen.exe") };
    context.native = { findOwnedProcess: async () => ({ ...context.report.updated_process, ...(drift === "process" ? { creation_ticks_utc: "987654321" } : {}) }) };
    context.call = async (name) => name === "identity_auth_status" ? { ...context.identity, phase: "authenticated", session_kind: "formal_device",
      personal_workspace_id: "c".repeat(32) } : { program_root: installation, installation_root: installation, data_root: context.paths.data,
      release: { build_id: context.report.seals.candidate_build } };
    await writeFile(join(evidence, "owner-readback-after.json"), JSON.stringify(preservation, null, 2) + "\n");
    const voiceConfig = join(evidence, "voice.json");
    await writeFile(voiceConfig, JSON.stringify({ schema_version: 1, reference_text: "Synthetic upgrade CPU guard fixture.",
      inputs: [{ slot: "reference", name: "fixture.wav", path: join(evidence, "fixture.wav"), bytes: 52 }] }), { flag: "wx" });
    const current = catalog(), settings = { roles: roles() }; let writes = 0, references = 0;
    if (drift === "endpoint") current.channels.at(-1).base_url = "http://127.0.0.1:12346/v1";
    if (drift === "role") settings.roles.vision = { enabled: true, channel_id: "unowned", model_id: "unowned" };
    if (drift === "credentials") current.channels[0].api_key_present = true;
    await assert.rejects(runOptionalInstalledCpuSpeech(context, preservation, { env: { [INSTALLED_CPU_SPEECH_ENV]: "1", [VOICE_TEST_CONFIG_ENV]: voiceConfig },
      ports: { front: async (path, body) => { if (body !== undefined) { writes++; throw new Error("test.unexpected_write"); }
        return path === "/api/settings" ? settings : current; } },
      readReference: async () => { references++; throw new Error("test.stop_before_any_speech_write"); } }), /cpu_speech_failed_no_replay/);
    assert.equal(writes, 0); assert.equal(references, drift === null ? 1 : 0);
    assert.equal(context.report.installed_cpu_speech.attempts.length, 0);
    assert.equal(preservation.saved_user_configuration.original_public_values_unchanged, false);
    await assert.rejects(runOptionalInstalledCpuSpeech(context, preservation, { env: { [INSTALLED_CPU_SPEECH_ENV]: "1" } }), /already_attempted_no_replay/);
  }
});
