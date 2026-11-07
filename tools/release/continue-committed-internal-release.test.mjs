import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdir, mkdtemp, readFile, rm, rmdir, unlink, writeFile } from "node:fs/promises";
import { dirname, join, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";
import test from "node:test";
import { assertReadonlyNativeCommand, claimCommittedContinuation, committedBeforeRoleStorage, completeRemainingOwnerChecks, parseArguments, validateCommittedOriginal,
  validateOriginalCompletion, validateRetainedTransactionMetadata } from "./continue-committed-internal-release.mjs";
import { closeOwnedVerificationResources, committedSyntheticPrimaryUpdate, readCommittedUpgradeDefaultTemplates,
  readCommittedOwnerPreservation, restoredCommittedOwnerBaseline, runIndependentCommittedOwnerReadback, specimen } from "../verify/internal-release-owner-readback.mjs";

const digest = (value) => createHash("sha256").update(typeof value === "string" ? value : JSON.stringify(value)).digest("hex");
const zero = { code: 0, signal: null };
function fixture() {
  const identity = { person_id: "a".repeat(64), device_id: "b".repeat(32), workspace_id: "c".repeat(32), build_id: "d".repeat(64) };
  const before = { status: "passed", phase: "before_upgrade", auth_mode: "normal", native_persistent_owners: { normal_identity: identity } };
  const original = { kind: "internal_release_same_schema_update", status: "HOLD_failed_or_unknown_no_replay", stage: "probe_login_and_readback_attempted",
    failure: { code: "internal_update.owner_hook_failed", owner_code: "owner_readback.after_failed_no_replay" },
    counters: { original_update_attempts: 1, business_retries: 0, model_calls_issued: 0 },
    commit: { outcome: "committed", phase: "activated_without_data_migration" }, transaction_proof: { data_snapshot_unchanged: true },
    baseline_natural_exit: zero, baseline_output_completion: { complete: true }, owner_readback: { before }, seals: { baseline_build: identity.build_id, candidate_build: "e".repeat(64) },
    data: "I:/fixture/data", updated_process: { pid: 42, executable: "I:/fixture/releases/new/yichen.exe", creation_ticks_utc: "123456789012345678" },
    native_readback: { same_person: true, same_device: true, device_created: false, build_id: "e".repeat(64), data_root: "I:/fixture/data", program_root: "I:/fixture/releases/new" } };
  const failure = { state: "held_no_replay", provider_closed: true, provider_failure_code: null, http_failure: null,
    owner_evidence: { readback: {} }, local_provider_audit: Array.from({ length: 8 }, (_, step) => ({ phase: "seed", step })) };
  return { original, failure, before, nativeBefore: { status: "passed", identity }, intents: [{ phase: "seed" }] };
}

test("continuation requires exact reviewed flags and does not accept arbitrary commands", () => {
  const args = ["--original-receipt", ".validation/old/receipt.json", "--expected-original-sha256", "a".repeat(64),
    "--evidence-root", ".validation/new", "--debug-port", "9222", "--execute-reviewed-continuation", "--with-installed-cpu-speech", "--normal-exit-after-readback"];
  assert.equal(parseArguments(args).port, 9222);
  assert.throws(() => parseArguments(args.slice(0, -1)), /explicit_authorization/);
  assert.throws(() => parseArguments([...args, "--command", "anything"]), /unknown_or_duplicate/);
});

test("readonly native grant includes full business listing/content but excludes seeds and exit commands", () => {
  for (const command of ["xingshi.formal.business.query", "xingshi.formal.business.get", "notebook.operation_get",
    "component.user_data.read", "llm.management.providers.snapshot"]) assert.doesNotThrow(() => assertReadonlyNativeCommand(command));
  for (const command of ["notebook.commit", "component.user_data.atomic_replace", "identity.create", "desktop.exit_confirm"])
    assert.throws(() => assertReadonlyNativeCommand(command), /unapproved_native_mutation/);
});

test("only committed, authenticated, pre-readback original HOLD can qualify", () => {
  const f = fixture(), snapshot = structuredClone(f);
  validateCommittedOriginal(f.original, f.failure, f.before, f.nativeBefore, f.intents);
  assert.deepEqual(f, snapshot);
  for (const mutate of [
    (v) => { v.original.commit.outcome = "uncertain"; },
    (v) => { v.original.counters.original_update_attempts = 2; },
    (v) => { v.failure.http_failure = { outcome: "unknown" }; },
    (v) => { v.intents.push({ phase: "readback" }); },
    (v) => { v.failure.local_provider_audit[7].phase = "readback"; },
    (v) => { v.original.native_readback.device_created = true; },
  ]) {
    const v = structuredClone(f); mutate(v);
    assert.throws(() => validateCommittedOriginal(v.original, v.failure, v.before, v.nativeBefore, v.intents), /committed_supplement/);
  }
});

test("committed role-file absence comes only from the exact sealed original complete backup inventory", () => {
  const person = "a".repeat(64), inventorySha = "b".repeat(64), session = "c".repeat(64);
  const old = { backup_root: "I:/fixture/backup", data: "I:/fixture/installed-baseline/data", commit: { session_id: session },
    seals: { baseline_build: "d".repeat(64) }, transaction_proof: { inventory_sha256: inventorySha },
    backup_readback: { "old-data": { files: 1, directories: 1 } } };
  const owner = { person_id: person, device_id: "e".repeat(32), build_id: old.seals.baseline_build };
  const inventory = { data: [{ path: "unrelated.txt", size_bytes: 1, sha256: "f".repeat(64) }], data_directories: ["sidecars"] };
  const reference = { path: join(old.backup_root, `yichen-upgrade-${session}`, "backup-inventory.json"), sha256: inventorySha };
  const before = JSON.stringify({ old, owner, inventory, reference });
  const result = committedBeforeRoleStorage(old, owner, inventory, reference);
  assert.equal(result.absent, true); assert.equal(result.source, "original_committed_backup_inventory");
  assert.equal(result.build_id, owner.build_id); assert.deepEqual(result.inventory, reference);
  const present = structuredClone(inventory); present.data[0].path = `sidecars/beichen/${person}/runtime_state/beichen_hub/native_frontend.json`;
  assert.equal(committedBeforeRoleStorage(old, owner, present, reference).absent, false);
  for (const mutate of [
    (v) => { v.reference.sha256 = "0".repeat(64); },
    (v) => { v.reference.path = "I:/other/backup-inventory.json"; },
    (v) => { v.owner.build_id = "0".repeat(64); },
    (v) => { v.inventory.data = []; },
    (v) => { v.inventory.data[0].path = "../native_frontend.json"; },
    (v) => { v.inventory.data_directories[0] = `sidecars/beichen/${person}/runtime_state/beichen_hub/native_frontend.json`; },
  ]) { const v = structuredClone({ old, owner, inventory, reference }); mutate(v);
    assert.throws(() => committedBeforeRoleStorage(v.old, v.owner, v.inventory, v.reference), /committed_supplement\./); }
  assert.equal(JSON.stringify({ old, owner, inventory, reference }), before);
});

test("committed rebind updates only the original proved synthetic row and never disables or creates a channel", () => {
  const sample = specimen("1".repeat(24));
  const original = { channel_id: "internal_owner_" + "1".repeat(24), provider_id: "synthetic_internal_owner", adapter: "openai",
    channel_role: "chat", enabled: true, base_url: "http://127.0.0.1:12345/v1", auth_kind: "bearer", max_concurrent: 1,
    headers: {}, options: { api_variant: "openai_chat_completions" }, models: [{ model_id: "synthetic-internal-owner-continuity" }],
    api_key_present: true };
  const baseline = { sample, savedOwnerConfiguration: { beichen: { channels: { [original.channel_id]: structuredClone(original) } } } };
  const preservation = { proof: { status: "passed" }, originalChannel: original };
  const provider = { base_url: "http://127.0.0.1:23456/v1", token: "nonsecret-internal-owner-" + "2".repeat(48) };
  const source = JSON.stringify({ baseline, preservation });
  const payload = committedSyntheticPrimaryUpdate(baseline, preservation, provider);
  assert.equal(payload.channel_id, original.channel_id); assert.equal(payload.original_channel_id, original.channel_id);
  assert.equal(payload.enabled, true); assert.deepEqual(payload.models, original.models);
  assert.equal(payload.base_url, provider.base_url); assert.equal(payload.api_key, provider.token);
  for (const mutate of [
    (v) => { v.preservation.proof.status = "failed"; },
    (v) => { v.preservation.originalChannel.channel_id = "custom-user-channel"; },
    (v) => { v.preservation.originalChannel.enabled = false; },
    (v) => { v.preservation.originalChannel.models[0].model_id = "another"; },
    (v) => { v.provider.base_url = "https://example.com/v1"; },
  ]) { const v = structuredClone({ baseline, preservation, provider }); mutate(v);
    assert.throws(() => committedSyntheticPrimaryUpdate(v.baseline, v.preservation, v.provider)); }
  assert.equal(JSON.stringify({ baseline, preservation }), source);
  const sourceCode = runIndependentCommittedOwnerReadback.toString();
  assert(!sourceCode.includes('enabled: false')); assert(!sourceCode.includes('ports.front("/api/settings",'));
  assert.equal((sourceCode.match(/ports\.front\("\/api\/llm\/channels",/g) ?? []).length, 1);
});

test("committed preservation waits on the existing bounded workbench reader and fails closed before source-mismatched templates", async () => {
  const source = readCommittedOwnerPreservation.toString();
  assert(source.indexOf("await waitForOwnerWorkbench(context)") < source.indexOf("await readSavedOwnerConfiguration(context, ports)"));
  assert(source.includes("normalizeUpgradeDefaultAvailability(original, saved, sealedDefaultTemplates.before, sealedDefaultTemplates.after)"));
  assert(source.includes("assertUpgradeDefaultTemplateCatalog(catalog, sealedDefaultTemplates.after, expectedPrimary)"));
  const context = { report: { seals: { baseline_build: "a".repeat(64), baseline_manifest_sha256: "b".repeat(64),
    candidate_build: "c".repeat(64), candidate_manifest_sha256: "d".repeat(64) } },
    committedContinuation: { validated: true, source_build_id: "0".repeat(64) } };
  await assert.rejects(readCommittedUpgradeDefaultTemplates(context, {}), /supplement_default_source_binding_changed/);
});

test("committed default sources use sealed old-program plus the actual target and never infer old role absence from current Data", async (t) => {
  const workspace = fileURLToPath(new URL("../../", import.meta.url));
  const fixtureRoot = await mkdtemp(join(workspace, ".validation/committed-default-source-unit-"));
  t.after(async () => { assert.ok(resolve(fixtureRoot).startsWith(resolve(workspace, ".validation") + sep)); await rm(fixtureRoot, { recursive: true }); });
  const installation = join(fixtureRoot, "installed-baseline"), backup = join(fixtureRoot, "backup"), evidence = join(fixtureRoot, "evidence");
  await mkdir(evidence);
  const identity = { person_id: "a".repeat(64), device_id: "b".repeat(32) }, sourceBuild = "c".repeat(64), targetBuild = "d".repeat(64);
  const session = "e".repeat(64), inventorySha = "f".repeat(64), targetRoot = join(installation, "releases", targetBuild);
  const sourcePath = "runtime/beichen-sidecar/_internal/core/llm_core/config/channels.json";
  const bytes = await readFile(join(workspace, "core/llm_core/config/channels.json")), sha = (value) => createHash("sha256").update(value).digest("hex");
  const hashes = {};
  for (const [side, root, build] of [["before", join(backup, `yichen-upgrade-${session}`, "old-program"), sourceBuild], ["after", targetRoot, targetBuild]]) {
    const path = join(root, sourcePath); await mkdir(dirname(path), { recursive: true }); await writeFile(path, bytes);
    const manifest = Buffer.from(JSON.stringify({ build_id: build, program_files: [{ path: sourcePath, size_bytes: bytes.length, sha256: sha(bytes) }] }));
    await writeFile(join(root, "yichen-release-manifest.json"), manifest); hashes[side] = sha(manifest);
  }
  const old = { backup_root: backup, data: join(installation, "data"), commit: { session_id: session },
    seals: { baseline_build: sourceBuild }, transaction_proof: { inventory_sha256: inventorySha }, backup_readback: { "old-data": { files: 0, directories: 0 } } };
  const owner = { ...identity, build_id: sourceBuild }, reference = { path: join(backup, `yichen-upgrade-${session}`, "backup-inventory.json"), sha256: inventorySha };
  const role = committedBeforeRoleStorage(old, owner, { data: [], data_directories: [] }, reference);
  await mkdir(dirname(role.path), { recursive: true }); await writeFile(role.path, "{}");
  const context = { identity, paths: { workspace, fixtureRoot, installation, data: old.data, root: evidence, backup },
    report: { seals: { baseline_build: sourceBuild, baseline_manifest_sha256: hashes.before,
      candidate_build: targetBuild, candidate_manifest_sha256: hashes.after } },
    committedContinuation: { validated: true, source_build_id: sourceBuild, source_manifest_sha256: hashes.before,
      candidate_build_id: targetBuild, candidate_manifest_sha256: hashes.after, session_id: session, inventory_sha256: inventorySha },
    committedBeforeRoleStorage: role,
    native: { findOwnedProcess: async (executable) => ({ pid: 42, executable, creation_ticks_utc: "123456789" }) },
    call: async (name) => name === "identity_auth_status" ? { ...identity, phase: "authenticated", session_kind: "formal_device", personal_workspace_id: "1".repeat(32) }
      : { program_root: targetRoot, installation_root: installation, data_root: old.data, release: { build_id: targetBuild } } };
  const sources = await readCommittedUpgradeDefaultTemplates(context, { nativeOwners: { owner } });
  assert.equal(sources.before.source.manifest_sha256, hashes.before); assert.equal(sources.after.source.manifest_sha256, hashes.after);
  assert.equal(sources.before.role_storage.absent, true); assert.equal(sources.after.role_storage.absent, false);
  assert.equal(sources.before.role_storage.path, sources.after.role_storage.path);
  const altered = { ...context, committedContinuation: { ...context.committedContinuation, source_manifest_sha256: "0".repeat(64) } };
  await assert.rejects(readCommittedUpgradeDefaultTemplates(altered, { nativeOwners: { owner } }), /supplement_default_source_binding_changed/);
});

test("retained Preview Attempt Commit gates receive the sealed old manifest pin, never a learned current-data value", () => {
  const oldBuild = "c35615da9dfb2055ee94f7a24f94f3ed09345c1f2b05c1a3cad753930cdb9730";
  const oldManifest = "12fba956c40534cbd0499a8e787952cb6f9b3e7cff74d9062e721b656fe86737";
  const target = "b".repeat(64), session = "c".repeat(64), inventory = "d".repeat(64);
  const paths = { installation: "I:/fixture/installed-baseline", data: "I:/fixture/installed-baseline/data", backup: "I:/fixture/backup" };
  const journalPath = `I:/fixture/backup/yichen-upgrade-${session}/maintenance-journal.json`;
  const plan = { schema_version: 1, ready: true, scope: "whole_release_program_only", installation_layout: "flat_default_data", activation: null,
    installation_root: paths.installation, resource_root: paths.installation, data_root: paths.data, backup_root: paths.backup,
    current_build_id: oldBuild, candidate_build_id: target, candidate_root: "I:/fixture/candidate" };
  const locator = { schema_version: 1, outcome: "uncertain", phase: null, session_id: session,
    current_build_id: oldBuild, candidate_build_id: target, journal_path: journalPath };
  const completion = { schema_version: 1, outcome: "committed", phase: "activated_without_data_migration", session_id: session,
    current_build_id: oldBuild, candidate_build_id: target, active_build_id: target, journal_path: journalPath,
    error: null, error_code: null, application_started: true, authenticated_owner_readback_performed: false };
  const previous = { schema_version: 1, installation_root: paths.installation, data_root: paths.data, base_build_id: oldBuild,
    active_build_id: null, previous_build_id: null, session_id: session };
  const descriptor = { ...previous, active_build_id: target };
  const transition = "a07_empty_meme_catalog_schema_0_to_1";
  const journal = { schema_version: 2, phase: completion.phase, error_code: null, inventory_sha256: inventory, owner_validation: null,
    request: { session_id: session, expected_build_id: target, installation_root: paths.installation, program_root: paths.installation,
      data_root: paths.data, backup_root: paths.backup, candidate_root: plan.candidate_root }, activation: { previous, candidate: descriptor },
    program_only_validation: { scope: "whole_release_program_only_deferred_empty_meme_initialization", data_snapshot_unchanged: true,
      owner_contracts_unchanged: false, authenticated_owner_readback_performed: false },
    read_only_inspection: { schema_version: 1, read_only: true, supported: true, block_reasons: [], deferred_empty_meme_initialization: {
      schema_version: 1, scope: transition, source_build_id: oldBuild, source_schema_version: 0, target_schema_version: 1,
      supported: true, block_reasons: [], identity_catalog: { path: "identities/catalog.json", size_bytes: 64, sha256: inventory },
      libraries: [{ person_id: "test_person", path: "sidecars/beichen/test_person/meme_library/catalog.sqlite3", status: "empty_unversioned",
        schema_version: 0, item_count: 0, item_tag_count: 0, size_bytes: 4096, sha256: inventory }] } } };
  const original = { seals: { baseline_build: oldBuild, baseline_manifest_sha256: oldManifest, candidate_build: target,
    candidate_manifest_sha256: "e".repeat(64), installer_sha256: "f".repeat(64) }, preview: plan, attempt: locator, commit: completion,
    persistent_catalog: { transition_scope: transition }, transaction_proof: { session_id: session, phase: completion.phase, inventory_sha256: inventory } };
  const metadata = { plan, locator, completion, journal, descriptor }, saved = structuredClone(original);
  assert.equal(validateRetainedTransactionMetadata(original, metadata, paths).expected.baselineManifestSha256, oldManifest);
  assert.deepEqual(original, saved);
  const missing = structuredClone(original); delete missing.seals.baseline_manifest_sha256;
  assert.throws(() => validateRetainedTransactionMetadata(missing, metadata, paths), /original_seals_incomplete/);
  const wrong = structuredClone(original); wrong.seals.baseline_manifest_sha256 = "0".repeat(64);
  assert.throws(() => validateRetainedTransactionMetadata(wrong, metadata, paths), /deferred_empty_meme_evidence_invalid/);
});

test("late original exit and complete EOF are independent facts without changing HOLD", () => {
  const original = { input_installer: "I:/fixture/setup.exe", status: "HOLD_failed_or_unknown_no_replay",
    processes: [{ pid: 7, executable: "I:/fixture/setup.exe" }] };
  const base = { kind: "original_installer_process_observation", pid: 7, executable: original.input_installer, business_verdict_changed: false };
  assert.deepEqual(validateOriginalCompletion({ ...base, event: "process-exit", facts: zero }, original, "process-exit"), zero);
  const lane = { readable_present: true, readable_end: true, readable_close: true, writer_present: true,
    writer_finish: true, writer_close: true, readable_error: null, writer_error: null };
  const facts = { complete: true, timed_out: false, missing_facts: [], child_exit: zero, child_close: zero, stdout: lane, stderr: lane };
  validateOriginalCompletion({ ...base, event: "output-completion", facts }, original, "output-completion");
  assert.equal(original.status, "HOLD_failed_or_unknown_no_replay"); assert.equal(original.processes[0].exit, undefined);
  assert.throws(() => validateOriginalCompletion({ ...base, pid: 8, event: "process-exit", facts: zero }, original, "process-exit"), /mismatch/);
  assert.throws(() => validateOriginalCompletion({ ...base, event: "output-completion", facts: { ...facts, complete: false } }, original, "output-completion"), /eof_incomplete/);
});

test("all readonly preservation precedes a single new task and CPU, without touching host env", async () => {
  const before = { status: "passed", retained: "original-sealed-baseline" };
  const calls = [], context = { report: { counters: { new_readback_tasks: 0 }, owner_readback: { before } } }, originalEnv = { ...process.env };
  const after = { status: "passed" };
  const ownerApi = { INSTALLED_CPU_SPEECH_ENV: "YICHEN_VERIFY_INSTALLED_CPU_SPEECH",
    readCommittedOwnerPreservation: async () => { calls.push("preservation"); return { proof: { status: "passed" } }; },
    runIndependentCommittedOwnerReadback: async (_, __, preserved) => { assert.equal(preserved.proof.status, "passed"); calls.push("new-readback"); return after; },
    runOptionalInstalledCpuSpeech: async (ctx, value, options) => { assert.equal(value, after); assert.equal(ctx.report.owner_readback.before, before);
      assert.equal(options.env.YICHEN_VERIFY_INSTALLED_CPU_SPEECH, "1"); calls.push("cpu"); } };
  await completeRemainingOwnerChecks(context, {}, { ownerApi, claim: async () => { calls.push("claim"); return {}; },
    persist: async () => calls.push(`persist:${context.report.stage}`) });
  assert.deepEqual(calls.filter((v) => !v.startsWith("persist:")), ["preservation", "claim", "new-readback", "cpu"]);
  assert.equal(digest({ ...process.env }), digest(originalEnv), "host environment changed");
});

test("preservation or unknown new-task failure never seeds, retries, or reaches CPU", async () => {
  for (const failAt of ["preservation", "readback"]) {
    const calls = [], context = { report: { counters: { new_readback_tasks: 0 } } };
    const ownerApi = {
      readCommittedOwnerPreservation: async () => { calls.push("preservation"); if (failAt === "preservation") throw new Error("stopped"); return { proof: {} }; },
      runIndependentCommittedOwnerReadback: async () => { calls.push("readback"); throw new Error("unknown_no_replay"); },
      runOptionalInstalledCpuSpeech: async () => { calls.push("cpu"); },
    };
    await assert.rejects(completeRemainingOwnerChecks(context, {}, { ownerApi, claim: async () => ({}) }));
    assert.deepEqual(calls, failAt === "preservation" ? ["preservation"] : ["preservation", "readback"]);
  }
});

test("business baseline is restored from before receipts, not from the new channel nonce", () => {
  const sample = specimen("1".repeat(24)), memory = { record_id: "old-record", content_preview: `${sample.source_query}\nold body` };
  const before = { status: "passed", phase: "before_upgrade", auth_mode: "normal", conversation: { acknowledged: true, local_provider_calls: 8 },
    memory: { record_id: memory.record_id, projection_sha256: digest(memory) }, note: { content_sha256: digest(sample.note) },
    registered_catalog: { protocol_id: sample.definition.protocol_id }, candidate_files: [{ path: "old.txt", sha256: "f".repeat(64) }] };
  const nativeBefore = { status: "passed", phase: "seed_readback", identity: { process: { pid: 1 } },
    notebook: { document: { id: "original" }, receipt: {}, template: { id: "template" }, checkpoint: {},
      office: Object.fromEntries(["workbook", "deck"].map((kind) => [kind, { document: { nativeDocument: { kind } }, receipt: {} }])) },
    multimedia: { native_snapshot: { revision: 2 } }, education: { instance_id: "old-instance", document_revision: 5, validated_state: { old: true } } };
  const baseline = restoredCommittedOwnerBaseline(before, { native_source_projection: memory, saved_user_configuration: { old: true } }, nativeBefore,
    [{ command: "notebook.template_commit", intent: { template_id: "template", operation_id: "old-op" } }],
    { notebook: { encodeNative: JSON.stringify }, officeNative: { encodeNativeOfficeDocument: (v) => new TextEncoder().encode(JSON.stringify(v)) } });
  assert.equal(baseline.sample.marker, sample.marker); assert.equal(baseline.memory.record_id, "old-record");
  assert.equal(baseline.nativeOwners.notebook.template_operation_id, "old-op");
  assert.equal(Object.hasOwn(baseline.nativeOwners.notebook, "accepted_auth_epoch"), false);
});

test("independent readback cannot start a provider before preservation has passed", async () => {
  await assert.rejects(runIndependentCommittedOwnerReadback({ continuationPhase: "readonly_preservation" }, {}, {}), /preservation_first_required/);
});

test("same committed transaction cannot claim a second attempt in another evidence directory", async () => {
  const base = fileURLToPath(new URL("../../.validation/", import.meta.url));
  const workspace = await mkdtemp(join(base, "committed-continuation-unit-"));
  const validation = join(workspace, ".validation"); await mkdir(validation);
  let first;
  try {
    const binding = { session_id: "a".repeat(64) };
    first = await claimCommittedContinuation(workspace, binding, join(validation, "new-a"));
    const original = await readFile(first.path, "utf8");
    await assert.rejects(claimCommittedContinuation(workspace, binding, join(validation, "new-b")), /already_claimed_no_replay/);
    assert.equal(await readFile(first.path, "utf8"), original);
  } finally {
    if (first) await unlink(first.path);
    await rmdir(validation); await rmdir(workspace);
  }
});

test("a pre-configuration failure releases only the newly owned loopback provider", async () => {
  const fixtureRoot = "I:/yichen/.validation/not-executed-continuation-provider-fixture";
  const context = { identity: { person_id: "a".repeat(64), device_id: "b".repeat(32) },
    paths: { workspace: "I:/yichen", fixtureRoot, installation: `${fixtureRoot}/installed-baseline`,
      data: `${fixtureRoot}/installed-baseline/data`, root: `${fixtureRoot}/new-run` },
    continuationPhase: "readonly_preservation_passed", report: { counters: { new_readback_tasks: 0 } },
    call: async () => { throw new Error("fixture_native_readonly_failure"); } };
  await assert.rejects(runIndependentCommittedOwnerReadback(context, { sample: specimen("2".repeat(24)),
    seedEvidence: {}, memory: { record_id: "original" }, savedOwnerConfiguration: { beichen: { roles: {} } } },
  { proof: { status: "passed" }, originalChannel: {}, savedOwnerConfiguration: {} }));
  const cleanup = await closeOwnedVerificationResources(context);
  assert.equal(cleanup.status, "closed");
  assert.equal(cleanup.providers.length, 1); assert.equal(cleanup.providers[0].listening, false);
  assert.equal(context.report.counters.new_readback_tasks, 0);
  await assert.rejects(runIndependentCommittedOwnerReadback(context, {}, {}), /preservation_first_required/);
});
