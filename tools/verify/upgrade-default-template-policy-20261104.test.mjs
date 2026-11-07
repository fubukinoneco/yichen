import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtemp, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { dirname, join, resolve, sep } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { assertOnlyLocalChannel, assertUpgradeDefaultTemplateCatalog, assertUpgradeModelRoles, cpuDefaultTemplateProjection,
  MODEL, normalizeUpgradeDefaultAvailability, readUpgradeDefaultTemplates } from "./internal-release-owner-readback.mjs";

const workspace = fileURLToPath(new URL("../../", import.meta.url));
const raw = JSON.parse(await readFile(join(workspace, "core/llm_core/config/channels.json")));
const defaults = cpuDefaultTemplateProjection(raw);
const own = { channel_id: "internal_owner_" + "a".repeat(24), base_url: "http://127.0.0.1:12345/v1" };
const digest = (bytes) => createHash("sha256").update(bytes).digest("hex");
function snapshot(projected, fixture = true) {
  const channels = structuredClone(projected ? defaults.channels : defaults.original_channels).map((channel) => ({ ...channel,
    api_key_present: false, credential_ref_present: false, credential_ready: channel.auth_kind === "none", credential_source: "none" }));
  if (fixture) channels.push({ ...own, provider_id: "synthetic_internal_owner", adapter: "openai", channel_role: "chat", enabled: true,
    auth_kind: "bearer", max_concurrent: 1, headers: {}, options: { api_variant: "openai_chat_completions" },
    models: [{ model_id: MODEL, provider_model: MODEL, operations: ["chat"], capabilities: ["tool_calling"], default_parameters: {} }],
    api_key_present: true, credential_ref_present: false, credential_ready: true, credential_source: "direct_api_key" });
  const routes = channels.flatMap((channel) => channel.models.map((model) => ({ channel_id: channel.channel_id, provider_id: channel.provider_id,
    adapter: channel.adapter, channel_role: channel.channel_role, enabled: channel.enabled, max_concurrent: channel.max_concurrent,
    credential_ready: channel.credential_ready, credential_source: channel.credential_source, activatable: channel.credential_ready,
    selectable: channel.enabled && channel.credential_ready,
    unavailable_reason: channel.enabled && channel.credential_ready ? null : !channel.credential_ready ? "credential_missing" : "channel_disabled",
    model_id: model.model_id, provider_model: model.provider_model, operations: [...model.operations].sort(),
    capabilities: [...model.capabilities].sort(), default_parameters: model.default_parameters })));
  return { channels, routes };
}
function roles(fixture = false) {
  return { primary_chat: fixture ? { enabled: true, channel_id: own.channel_id, model_id: MODEL } : null,
    vision: null, embedding: null, rerank: null,
    stt: { enabled: false, channel_id: "local_stt", model_id: "sensevoice_zh_int8" },
    tts: { enabled: false, channel_id: "local_tts", model_id: "vits_aishell3_zh_int8" } };
}

test("upgrade source original defaults and candidate availability projection are both exact sealed choices", () => {
  const before = snapshot(false), after = snapshot(true);
  assert.equal(assertUpgradeDefaultTemplateCatalog(before, defaults, own).routable_external_models, 0);
  const guarded = assertUpgradeDefaultTemplateCatalog(after, defaults, own);
  assert.equal(guarded.default_configuration_exact, true);
  assert.equal(guarded.enabled_nonfixture_channel_count, after.channels.filter((row) => row.channel_id !== own.channel_id && row.enabled).length);
  assert.equal(guarded.owned_enabled_channel_count, 1);
  assertUpgradeDefaultTemplateCatalog(snapshot(false, false), defaults);
  assertUpgradeDefaultTemplateCatalog(snapshot(true, false), defaults);
  assert.throws(() => assertOnlyLocalChannel(after, own), /nonfixture_enabled_model_channel_refused/);
});

test("upgrade rejects custom endpoints, headers, options, credentials, unknown fields, route drift and a changed own fixture", () => {
  for (const change of [
    (c) => { c.channels[0].base_url = "https://custom.invalid"; },
    (c) => { c.channels[0].headers.extra = "custom"; },
    (c) => { c.channels[0].options.num_threads = 9; },
    (c) => { c.channels[0].api_key_present = true; },
    (c) => { c.channels[0].unknown_public_field = true; },
    (c) => { c.routes[0].unknown_public_field = true; },
    (c) => { c.routes[0].max_concurrent = 9; },
    (c) => { c.channels.at(-1).headers.extra = "changed-fixture"; },
    (c) => { c.channels.at(-1).options.api_variant = "responses"; },
    (c) => { c.channels.at(-1).models[0].capabilities.push("unrequested"); },
  ]) { const candidate = snapshot(true); change(candidate); assert.throws(() => assertUpgradeDefaultTemplateCatalog(candidate, defaults, own)); }
  const changed = structuredClone(raw); changed.channels[0].unknown_config_field = true;
  assert.throws(() => cpuDefaultTemplateProjection(changed), /unknown_configuration_field/);
});

test("only owned primary is active; exact official disabled local speech bindings remain unchanged", () => {
  const before = roles(), after = roles(true);
  assertUpgradeModelRoles({ roles: before }, defaults);
  assertUpgradeModelRoles({ roles: after }, defaults, own, before);
  for (const change of [
    (r) => { r.vision = { enabled: true, channel_id: "deepseek", model_id: "deepseek_flash" }; },
    (r) => { r.stt.enabled = true; },
    (r) => { r.tts.model_id = "unproved-local-model"; },
    (r) => { r.rerank = { enabled: false, channel_id: "custom", model_id: "custom" }; },
    (r) => { r.unknown_role = null; },
    (r) => { r.primary_chat.channel_id = "other-owned-looking-channel"; },
    (r) => { r.tts = null; },
  ]) { const candidate = roles(true); change(candidate); assert.throws(() => assertUpgradeModelRoles({ roles: candidate }, defaults, own, before)); }
});

test("comparison normalizes only doubly sealed default enabled deltas and retains both raw observations", () => {
  const asSaved = (catalog) => ({ beichen: { channels: Object.fromEntries(catalog.channels.map((channel) => [channel.channel_id, channel])) } });
  const before = asSaved(snapshot(false)), after = asSaved(snapshot(true));
  const originalBefore = JSON.stringify(before), originalAfter = JSON.stringify(after);
  const result = normalizeUpgradeDefaultAvailability(before, after, defaults, defaults);
  assert.ok(result.changes.length > 0); assert.ok(result.changes.every((row) => row.classification === "sealed_default_availability_projection_only"));
  assert.equal(JSON.stringify(before), originalBefore); assert.equal(JSON.stringify(after), originalAfter);
  assert.deepEqual(result.comparison, before);
  const changed = structuredClone(after); changed.beichen.channels.local_stt.options.num_threads = 9;
  assert.throws(() => normalizeUpgradeDefaultAvailability(before, changed, defaults, defaults), /cross_side_configuration_changed/);
  const unsealedTarget = structuredClone(defaults); unsealedTarget.original_channels[0].options.num_threads = 9;
  assert.throws(() => normalizeUpgradeDefaultAvailability(before, after, defaults, unsealedTarget), /cross_side_configuration_changed/);
  const custom = structuredClone(after); custom.beichen.channels[own.channel_id].enabled = false;
  assert.equal(normalizeUpgradeDefaultAvailability(before, custom, defaults, defaults).comparison.beichen.channels[own.channel_id].enabled, false);
});

test("only absent specialist storage permits the exact disabled local default projection", () => {
  const beforeRoles = roles(true); beforeRoles.stt = null; beforeRoles.tts = null;
  const afterRoles = roles(true), path = join(workspace, ".validation/inert-data/sidecars/beichen", "a".repeat(64), "runtime_state/beichen_hub/native_frontend.json");
  const sources = Object.fromEntries(["before", "after"].map((side, index) => [side, { ...structuredClone(defaults),
    source: { build_id: String(index + 1).repeat(64) }, role_storage: { absent: true, path,
      person_id: "a".repeat(64), device_id: "b".repeat(32), build_id: String(index + 1).repeat(64) } }]));
  assert.throws(() => assertUpgradeModelRoles({ roles: afterRoles }, defaults, own, beforeRoles), /unrelated_role_binding_changed/);
  assertUpgradeModelRoles({ roles: afterRoles }, sources.after, own, beforeRoles, sources.before);
  const saved = (projected, r) => ({ beichen: { roles: structuredClone(r),
    channels: Object.fromEntries(snapshot(projected).channels.map((c) => [c.channel_id, c])) } });
  const before = saved(false, beforeRoles), after = saved(true, afterRoles), rawAfter = JSON.stringify(after);
  const result = normalizeUpgradeDefaultAvailability(before, after, sources.before, sources.after);
  assert.deepEqual(result.comparison, before); assert.equal(JSON.stringify(after), rawAfter);
  assert.deepEqual(result.changes.filter((row) => row.role).map((row) => row.role), ["tts", "stt"]);
  for (const change of [
    (s) => { s.before.role_storage.absent = false; },
    (s) => { s.after.role_storage.absent = false; },
    (s) => { delete s.before.role_storage; },
    (s) => { s.after.role_storage.device_id = "c".repeat(32); },
    (s) => { s.after.role_storage.path += ".other"; },
    (s) => { s.after.role_storage.build_id = "f".repeat(64); },
    (_s, r) => { r.tts.enabled = true; },
    (_s, r) => { r.stt.model_id = "other"; },
  ]) {
    const copy = structuredClone(sources), r = roles(true); change(copy, r);
    assert.throws(() => assertUpgradeModelRoles({ roles: r }, copy.after, own, beforeRoles, copy.before));
  }
  const explicit = roles(true), changed = roles(true); changed.tts = null;
  assert.throws(() => assertUpgradeModelRoles({ roles: changed }, sources.after, own, explicit, sources.before), /unrelated_role_binding_changed/);
  for (const role of ["vision", "embedding", "rerank"]) {
    const changed = roles(true); changed[role] = { enabled: false, channel_id: "custom", model_id: "custom" };
    assert.throws(() => assertUpgradeModelRoles({ roles: changed }, sources.after, own, beforeRoles, sources.before));
  }
});

test("each upgrade side loads defaults only from its current normal owner process and pinned side manifest", async (t) => {
  const fixtureRoot = await mkdtemp(join(workspace, ".validation/upgrade-default-policy-unit-"));
  t.after(async () => { assert.ok(resolve(fixtureRoot).startsWith(resolve(workspace, ".validation") + sep)); await rm(fixtureRoot, { recursive: true }); });
  const installation = join(fixtureRoot, "installed-baseline"), evidence = join(fixtureRoot, "evidence"); await mkdir(evidence);
  const identity = { person_id: "a".repeat(64), device_id: "b".repeat(32) }, builds = { before: "c".repeat(64), after: "d".repeat(64) };
  const sourcePath = "runtime/beichen-sidecar/_internal/core/llm_core/config/channels.json", bytes = Buffer.from(JSON.stringify(raw));
  const hashes = {};
  for (const side of ["before", "after"]) {
    const root = side === "before" ? installation : join(installation, "releases", builds.after), path = join(root, sourcePath);
    await mkdir(dirname(path), { recursive: true }); await writeFile(path, bytes);
    const manifest = Buffer.from(JSON.stringify({ build_id: builds[side], program_files: [{ path: sourcePath, size_bytes: bytes.length, sha256: digest(bytes) }] }));
    await writeFile(join(root, "yichen-release-manifest.json"), manifest); hashes[side] = digest(manifest);
  }
  let side = "before";
  const context = { identity, paths: { workspace, fixtureRoot, root: evidence, installation, data: join(installation, "data") },
    report: { seals: { baseline_build: builds.before, baseline_manifest_sha256: hashes.before, candidate_build: builds.after, candidate_manifest_sha256: hashes.after } },
    native: { findOwnedProcess: async (executable) => ({ pid: 42, executable, creation_ticks_utc: "123456789" }) },
    call: async (name) => name === "identity_auth_status" ? { ...identity, phase: "authenticated", session_kind: "formal_device", personal_workspace_id: "e".repeat(32) }
      : { program_root: side === "before" ? installation : join(installation, "releases", builds.after), installation_root: installation,
        data_root: join(installation, "data"), release: { build_id: builds[side] } } };
  const originalDefaults = await readUpgradeDefaultTemplates(context, "before");
  assert.equal(originalDefaults.source.manifest_sha256, hashes.before);
  assert.equal(originalDefaults.role_storage.absent, true);
  side = "after";
  const updatedDefaults = await readUpgradeDefaultTemplates(context, "after");
  assert.equal(updatedDefaults.source.manifest_sha256, hashes.after);
  assert.equal(updatedDefaults.role_storage.absent, true);
  assert.equal(updatedDefaults.role_storage.path, originalDefaults.role_storage.path);
  await mkdir(dirname(updatedDefaults.role_storage.path), { recursive: true });
  await writeFile(updatedDefaults.role_storage.path, JSON.stringify({ roles: { tts: null, stt: null } }));
  assert.equal((await readUpgradeDefaultTemplates(context, "after")).role_storage.absent, false);
  await assert.rejects(readUpgradeDefaultTemplates(context, "before"), /current_side_build_changed/);
  context.report.seals.candidate_manifest_sha256 = "f".repeat(64);
  await assert.rejects(readUpgradeDefaultTemplates(context, "after"), /manifest_changed/);
});
