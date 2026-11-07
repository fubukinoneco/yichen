import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtemp, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { join, dirname, toNamespacedPath } from "node:path";
import test from "node:test";
import { A08, ROOT, claim, inspectFresh, normalEnvironment, parseArguments, readHistoricalActiveDescriptor, runFreshCpu,
  settleOriginal, validateFreshTarget, validateHistoricalStages } from "./finish-internal-release-stages.mjs";

const actor = { person_id: "c".repeat(64), device_id: "d".repeat(32), workspace_id: "e".repeat(32) };
function historical() {
  const program = join(ROOT, ".validation/synthetic-only/installed-baseline/releases", A08.build_id);
  const target = { pid: 42, executable: join(program, "yichen.exe"), creation_ticks_utc: "123456789012345678" };
  const before = { conversation: { request_id: "old-seed" }, registered_catalog: { id: "old" }, candidate_files: ["old-material"],
    native_persistent_owners: { normal_identity: { ...actor, process: { ...target, pid: 41 } } } };
  const original = { status: "HOLD_failed_or_unknown_no_replay", input_installer: join(ROOT, "build/synthetic-only.exe"),
    processes: [{ pid: 7, executable: join(ROOT, "build/synthetic-only.exe") }],
    installation: join(ROOT, ".validation/synthetic-only/installed-baseline"),
    data: join(ROOT, ".validation/synthetic-only/installed-baseline/data"), updated_process: target,
    commit: { outcome: "committed", phase: "activated_without_data_migration", session_id: "2".repeat(64) },
    counters: { original_update_attempts: 1 }, backup_readback: { "old-data": { files: 2 }, "old-program": { files: 3 } },
    seals: { baseline_build: "a".repeat(64), candidate_build: A08.build_id, candidate_manifest_sha256: A08.manifest_sha256, installer_sha256: A08.installer_sha256 },
    owner_readback: { before } };
  const binding = { validated: true, candidate_build_id: A08.build_id, source_build_id: original.seals.baseline_build,
    installer_sha256: A08.installer_sha256, session_id: original.commit.session_id, target_process: target, data_root: original.data };
  const supplement = { kind: "internal_release_committed_acceptance_supplement", schema_version: 1,
    status: "HOLD_failed_or_unknown_no_replay", stage: "installed_cpu_speech", original_hold_unchanged: true,
    counters: { installer_starts: 0, identity_creates: 0, seed_replays: 0, business_retries: 0, new_readback_tasks: 1 },
    failure: { code: "internal_update.owner_hook_failed", owner_code: "owner_readback.cpu_speech_failed_no_replay" }, original_binding: binding,
    readonly_preservation: { status: "passed", kind: "committed_owner_readonly_preservation", business_mutations: 0,
      all_original_public_configuration_compared_before_test_changes: true, original_binding: binding },
    owner_readback: { after: { kind: "internal_release_owner_readback", status: "passed", state: "readback_completed",
      conversation: { acknowledged: true, request_id: "new-readback", local_provider_calls: 5, real_provider_calls: 0 },
      registered_catalog: before.registered_catalog, candidate_files: before.candidate_files,
      native_persistent_owners: { normal_identity: { ...actor, build_id: A08.build_id, process: target } } } },
    installed_cpu_speech: { status: "failed", automatic_retries: 0, prewarm_calls: 0, attempts: [{}],
      http_failure: { http_status: 409, path: "/api/test/speech/synthesize", outcome: "rejected" } } };
  return { original, supplement };
}

test("only passed historical subphases are reused while both HOLD and original CPU failure remain unchanged", () => {
  const value = historical(), before = structuredClone(value);
  const result = validateHistoricalStages(value.original, value.supplement);
  assert.equal(result.original_status, "HOLD_failed_or_unknown_no_replay");
  assert.equal(result.original_upgraded_instance_cpu_verified, false);
  assert.equal(result.original_notebook_auth_epoch_compared, false);
  assert.deepEqual(value, before);
});

test("historical reuse refuses empty backups, a different artifact, unknown CPU outcome or changed original identity", () => {
  for (const change of [
    (v) => { v.original.backup_readback["old-data"].files = 0; },
    (v) => { v.original.seals.candidate_build = "f".repeat(64); },
    (v) => { v.supplement.installed_cpu_speech.http_failure.outcome = "unknown"; },
    (v) => { v.supplement.counters.seed_replays = 1; },
    (v) => { v.supplement.owner_readback.after.native_persistent_owners.normal_identity.device_id = "a".repeat(32); },
    (v) => { v.supplement.owner_readback.after.conversation.request_id = "old-seed"; },
  ]) { const value = historical(); change(value); assert.throws(() => validateHistoricalStages(value.original, value.supplement)); }
});

test("history mode is read-only and explicit execution and finite flags are mandatory", () => {
  const args = ["--mode", "history", "--original-receipt", ".validation/old.json", "--original-sha256", "a".repeat(64),
    "--supplement-receipt", ".validation/a03.json", "--supplement-sha256", "b".repeat(64)];
  assert.equal(parseArguments(args).mode, "history");
  assert.throws(() => parseArguments([...args, "--execute"]), /history_is_readonly/);
  assert.throws(() => parseArguments([...args, "--shell", "arbitrary"]), /arguments_invalid/);
  assert.throws(() => parseArguments([...args.slice(0, 1), "settlement", ...args.slice(2)]), /explicit_execution_required/);
  const frozen = ["--managed-evidence-root", join(ROOT, ".validation/new-managed"), "--frozen-active-descriptor",
    join(ROOT, ".validation/new-managed/source-active-release.json"), "--frozen-active-descriptor-sha256", "c".repeat(64)];
  assert.equal(parseArguments([...args, ...frozen]).historyOptions.frozenActiveDescriptor.sha256, "c".repeat(64));
  assert.throws(() => parseArguments([...args, ...frozen.slice(0, 2)]), /managed_frozen_descriptor_scope_invalid/);
  assert.throws(() => parseArguments([...args.slice(0, 1), "settlement", ...args.slice(2), ...frozen, "--execute"]), /managed_frozen_descriptor_scope_invalid/);
});

test("only the exact old active descriptor can be read through its same-byte managed snapshot after activation", async (t) => {
  const root = await mkdtemp(join(ROOT, ".validation/managed-descriptor-unit-"));
  t.after(async () => { assert(root.startsWith(join(ROOT, ".validation") + "\\")); await rm(root, { recursive: true }); });
  const workspace = join(root, "workspace"), installation = join(workspace, ".validation/installation");
  const managed = join(workspace, ".validation/managed-run"), live = join(installation, "active-release.json");
  await mkdir(installation, { recursive: true }); await mkdir(managed, { recursive: true });
  const bytes = Buffer.from(JSON.stringify({ active_build_id: A08.build_id, scope: "inert metadata only, no product or Data" }) + "\n");
  await writeFile(live, bytes, { flag: "wx" });
  const sha256 = createHash("sha256").update(bytes).digest("hex"), reference = { path: live, sha256 };
  const original = { installation }, supplement = { input_evidence: { original_active_descriptor: reference } };
  const before = structuredClone(supplement);
  assert.deepEqual((await readHistoricalActiveDescriptor(original, supplement, workspace)).reference, reference);
  const snapshot = join(managed, "source-active-release.json"); await writeFile(snapshot, bytes, { flag: "wx" });
  await writeFile(live, JSON.stringify({ active_build_id: "9".repeat(64) }) + "\n");
  await assert.rejects(readHistoricalActiveDescriptor(original, supplement, workspace), /evidence_pin_changed/);
  const options = { managedEvidenceRoot: managed, frozenActiveDescriptor: { path: snapshot, sha256 } };
  const observed = await readHistoricalActiveDescriptor(original, supplement, workspace, options);
  assert.deepEqual(observed.reference, reference); assert.deepEqual(observed.bytes, bytes); assert.deepEqual(supplement, before);
  for (const invalid of [
    { ...options, frozenActiveDescriptor: { path: join(managed, "arbitrary.json"), sha256 } },
    { ...options, managedEvidenceRoot: dirname(managed) },
    { ...options, frozenActiveDescriptor: { path: snapshot, sha256: "f".repeat(64) } },
    { ...options, frozenActiveDescriptor: { path: snapshot, sha256, another_reference: live } },
  ]) await assert.rejects(readHistoricalActiveDescriptor(original, supplement, workspace, invalid), /managed_frozen_descriptor_scope_invalid/);
  await assert.rejects(readHistoricalActiveDescriptor(original,
    { input_evidence: { original_active_descriptor: { path: snapshot, sha256 } } }, workspace, options), /historical_descriptor_pin_required/);
  await writeFile(snapshot, bytes.subarray(1));
  await assert.rejects(readHistoricalActiveDescriptor(original, supplement, workspace, options), /evidence_pin_changed|Unexpected/);
});

test("child environment removes confirmed overrides without changing the host or other valid fields", () => {
  const before = process.env.YICHEN_BEICHEN_RUNTIME_ROOT;
  const source = { PATH: "unchanged", Valid: "retained", yichen_beichen_runtime_root: "outside", Yichen_Data_Root: "outside" };
  const result = normalEnvironment("unused", "profile", 1234, { nativeEnvironment: () => ({ ...source }) });
  assert.deepEqual(result, { PATH: "unchanged", Valid: "retained" });
  assert.equal(process.env.YICHEN_BEICHEN_RUNTIME_ROOT, before); assert.equal(source.yichen_beichen_runtime_root, "outside");
});

async function fixture(t) {
  const root = await mkdtemp(join(ROOT, ".validation/split-stage-unit-"));
  t.after(async () => { assert(root.startsWith(join(ROOT, ".validation") + "\\")); await rm(root, { recursive: true }); });
  const workspace = join(root, "workspace"), evidenceRoot = join(workspace, ".validation/settlement"), oldRoot = join(workspace, ".validation/old");
  await mkdir(evidenceRoot, { recursive: true }); await mkdir(oldRoot, { recursive: true });
  const value = historical(), report = { commands: [], counters: { normal_exit_dispatches: 0 } };
  const summary = validateHistoricalStages(value.original, value.supplement);
  const history = { ...value, summary, references: { original: { path: toNamespacedPath(join(oldRoot, "receipt.json")), sha256: "a".repeat(64) } } };
  let exits = 0, connects = 0;
  const peer = { record: report, browser: { close: async () => {} } };
  const api = { findOwnedProcess: async () => summary.target, connectNative: async () => { connects++; return peer; }, delay: async () => {},
    invoke: async (_, name) => name === "identity_auth_status" ? { ...actor, personal_workspace_id: actor.workspace_id,
      phase: "authenticated", session_kind: "formal_device" } : { release: { build_id: A08.build_id }, pending: null,
      program_root: dirname(summary.target.executable), installation_root: value.original.installation, data_root: value.original.data },
    normalExit: async (_, directory, label, target, beforeConfirm) => { exits++; assert.deepEqual(target, summary.target);
      await beforeConfirm(); report.natural_exit = { status: "exited", natural_exit_code: 0 };
      report.exit_acknowledgement = { kind: "acknowledged", accepted: true }; } };
  const facts = { complete: true, timed_out: false, missing_facts: [], child_exit: { code: 0, signal: null }, child_close: { code: 0, signal: null },
    ...Object.fromEntries(["stdout", "stderr"].map((name) => [name, { readable_present: true, readable_end: true, readable_close: true,
      writer_present: true, writer_finish: true, writer_close: true, readable_error: null, writer_error: null }])) };
  for (const [name, event, payload] of [["process-exit", "process-exit", { code: 0, signal: null }], ["output-completion", "output-completion", facts]])
    await writeFile(join(oldRoot, `actual-a02-exe-update.${name}.json`), JSON.stringify({ kind: "original_installer_process_observation",
      event, pid: 7, executable: value.original.input_installer, business_verdict_changed: false, facts: payload }));
  return { history, api, report, context: { report, root: evidenceRoot, workspace, port: 1234, persist: async () => {} },
    counts: () => ({ exits, connects }) };
}

test("settlement closes only the pinned original normal identity and binds independent exit plus complete EOF without touching HOLD", async (t) => {
  const f = await fixture(t), original = structuredClone(f.history.original);
  await settleOriginal(f.context, f.history, { nativeApi: f.api });
  assert.equal(f.counts().exits, 1); assert.equal(f.report.counters.normal_exit_dispatches, 1);
  assert.equal(f.report.installer_output_completion.complete, true); assert.deepEqual(f.history.original, original);
  assert.equal(f.report.cdp_disconnected, true);
  const claimed = JSON.parse(await readFile(f.report.settlement_claim.path, "utf8")); assert.equal(claimed.automatic_reclaim_permitted, false);
  await assert.rejects(settleOriginal(f.context, f.history, { nativeApi: f.api }), /EEXIST/);
  assert.equal(f.counts().exits, 1);
});

test("wrong original process cannot connect and unknown exit is never replayed after the single claim", async (t) => {
  const f = await fixture(t);
  const wrong = { ...f.api, findOwnedProcess: async () => ({ ...f.history.summary.target, pid: 99 }) };
  await assert.rejects(settleOriginal(f.context, f.history, { nativeApi: wrong }), /original_process_not_live/);
  assert.equal(f.counts().connects, 0);
  let attempts = 0;
  f.api.normalExit = async (_, directory, label, target, beforeConfirm) => { attempts++; await beforeConfirm(); throw new Error("unknown exit"); };
  await assert.rejects(settleOriginal(f.context, f.history, { nativeApi: f.api }), /unknown exit/);
  await assert.rejects(settleOriginal(f.context, f.history, { nativeApi: f.api }), /EEXIST/);
  assert.equal(attempts, 1);
});

test("create-only claims never overwrite unknown prior attempts", async (t) => {
  const f = await fixture(t), path = join(f.context.root, "single.claim.json");
  await claim(path, { kind: "one" }); const original = await readFile(path, "utf8");
  await assert.rejects(claim(path, { kind: "two" }), /EEXIST/); assert.equal(await readFile(path, "utf8"), original);
});

test("explicit fresh CPU requires complete target and source pins and cannot borrow historical settlement or guess the artifact", () => {
  const target = { build_id: "1".repeat(64), manifest_sha256: "2".repeat(64), installer_sha256: "3".repeat(64), worker_sha256: "4".repeat(64) };
  const args = ["--mode", "fresh-cpu", "--execute", "--evidence-root", ".validation/unit-cpu", "--fresh-receipt", ".validation/unit-fresh/receipt.json",
    "--fresh-sha256", "5".repeat(64), "--target-build-id", target.build_id, "--target-manifest-sha256", target.manifest_sha256,
    "--target-installer-sha256", target.installer_sha256, "--target-worker-sha256", target.worker_sha256];
  const parsed = parseArguments(args);
  assert.equal(parsed.standaloneFresh, true); assert.deepEqual(parsed.target, target); assert.equal(parsed.original, undefined);
  assert.throws(() => parseArguments(args.slice(0, -2)), /explicit_fresh_target_arguments_invalid/);
  assert.throws(() => parseArguments([...args, "--original-receipt", ".validation/old.json"]), /explicit_fresh_target_arguments_invalid/);
  assert.throws(() => parseArguments(args.filter((value) => value !== "--execute")), /explicit_fresh_target_arguments_invalid/);
  assert.throws(() => validateFreshTarget({ build_id: target.build_id }), /explicit_fresh_target_pins_required/);
});

async function independentFreshFixture(t) {
  const root = await mkdtemp(join(ROOT, ".validation/explicit-fresh-cpu-unit-"));
  t.after(async () => { assert(root.startsWith(join(ROOT, ".validation") + "\\")); await rm(root, { recursive: true }); });
  const workspace = join(root, "workspace"), fixture = join(workspace, ".validation/fresh"), installation = join(fixture, "installed-baseline");
  await mkdir(installation, { recursive: true });
  const worker = "runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/sovits_worker.py";
  const python = "runtime/beichen-sidecar/_internal/runtime/gpt-sovits-minimal/python-runtime/python.exe";
  const inventory = [];
  for (const name of ["yichen.exe", worker, python, "runtime/beichen-sidecar/_internal/runtime/gpt-sovits-minimal/python-runtime/DLLs/inert.pyd"]) {
    const file = join(installation, name), bytes = Buffer.from("inert metadata fixture, never executed: " + name);
    await mkdir(dirname(file), { recursive: true }); await writeFile(file, bytes);
    inventory.push({ path: name, size_bytes: bytes.length, sha256: createHash("sha256").update(bytes).digest("hex") });
  }
  const manifest = { build_id: "1".repeat(64), program_files: inventory }, bytes = Buffer.from(JSON.stringify(manifest));
  await writeFile(join(installation, "yichen-release-manifest.json"), bytes);
  const target = { build_id: manifest.build_id, manifest_sha256: createHash("sha256").update(bytes).digest("hex"),
    worker_sha256: inventory.find((row) => row.path === worker).sha256, installer_sha256: "3".repeat(64) };
  const fresh = { kind: "internal_release_fresh_acceptance", status: "passed", ...target, installed_program: installation,
    application_starts: 0, old_data_inherited: false, steps: ["fresh-install", "existing-target-refusal", "installed-inventory", "cpu-required-files"]
      .map((name, index) => ({ name, natural_exit_code: index === 1 ? 2 : 0 })) };
  const path = join(fixture, "receipt.json");
  const save = async () => { const bytes = Buffer.from(JSON.stringify(fresh)); await writeFile(path, bytes); return { path, sha256: createHash("sha256").update(bytes).digest("hex") }; };
  return { workspace, installation, fresh, target, save, reference: await save() };
}

test("explicit fresh CPU binds installed manifest, exact worker and receipt artifact before any first start", async (t) => {
  const f = await independentFreshFixture(t), verified = await inspectFresh(f.reference, f.workspace, { target: f.target });
  assert.equal(verified.fresh.build_id, f.target.build_id); assert.deepEqual(verified.target, f.target);
  for (const field of ["build_id", "manifest_sha256", "installer_sha256", "worker_sha256"])
    await assert.rejects(inspectFresh(f.reference, f.workspace, { target: { ...f.target, [field]: "f".repeat(64) } }), /fresh_required|manifest_changed|worker_required/);
  await assert.rejects(inspectFresh({ ...f.reference, sha256: "f".repeat(64) }, f.workspace, { target: f.target }), /evidence_pin_changed/);
});

test("explicit fresh CPU refuses a started, inherited or nonfresh physical target instead of re-registering", async (t) => {
  const f = await independentFreshFixture(t);
  for (const [name, value] of [["application_starts", 1], ["old_data_inherited", true], ["status", "HOLD"]]) {
    const before = f.fresh[name]; f.fresh[name] = value;
    await assert.rejects(inspectFresh(await f.save(), f.workspace, { target: f.target }), /fresh_required/);
    f.fresh[name] = before;
  }
  const reference = await f.save(); await mkdir(join(f.installation, "data"));
  await assert.rejects(inspectFresh(reference, f.workspace, { target: f.target }), /already_started_or_managed/);
});

test("explicit fresh CPU uses its own first identity, recorded debug port and normal exit without old credentials or an update replay", async (t) => {
  const f = await independentFreshFixture(t), fresh = await inspectFresh(f.reference, f.workspace, { target: f.target });
  const root = join(f.workspace, ".validation/cpu"); await mkdir(root);
  const report = { processes: [], counters: { app_starts: 0, identity_creates: 0, normal_exit_dispatches: 0 } };
  const context = { report, root, workspace: f.workspace, target: f.target, persist: async () => {} };
  const person = "a".repeat(64), device = "b".repeat(32), ws = "c".repeat(32), process = { pid: 42, executable: join(f.installation, "yichen.exe"), creation_ticks_utc: "1234567890" };
  let registered = false, cpu = 0;
  const nativeApi = { availablePort: async () => 32123, nativeEnvironment: () => ({}), startOwned(exe, args) { assert.equal(exe, process.executable); assert.deepEqual(args, ["--background"]); assert.equal(report.debug_port, 32123); return { row: process }; },
    connectNative: async (_port, _report, _owned, url) => { assert.equal(url, "http://tauri.localhost/"); return { page: { evaluate: async () => ({ kind: "observed", visible: false }) } }; }, findOwnedProcess: async () => process,
    invoke: async (_peer, name) => {
      if (name === "identity_auth_status") return registered ? { phase: "authenticated", session_kind: "formal_device", person_id: person, device_id: device, personal_workspace_id: ws } : { phase: "locked", identity_count: 0 };
      if (name === "identity_create") { const path = join(f.installation, "data/identities", person, "formal.yid"); await mkdir(dirname(path), { recursive: true }); await writeFile(path, "inert synthetic backup"); registered = true;
        return { status: { phase: "backup_confirmation_required", person_id: person, device_id: device }, device_created: true, package_location: path }; }
      if (name === "identity_confirm_backup") return { status: { person_id: person, device_id: device } };
      assert.equal(name, "desktop_version_maintenance"); return { release: { build_id: f.target.build_id }, program_root: f.installation,
        installation_root: f.installation, data_root: fresh.data, pending: null };
    }, normalExit: async (_peer, _root, _label, target, before) => { assert.deepEqual(target, process); await before(); report.natural_exit = { code: 0, signal: null }; report.exit_acknowledgement = { kind: "acknowledged", accepted: true }; },
    waitForOwnedCompletion: async () => ({ complete: true, timed_out: false, missing_facts: [] }) };
  await runFreshCpu(context, null, fresh, null, { nativeApi, ownerApi: { runFreshInstalledCpuSpeech: async (owner, ref, options) => {
    cpu++; assert.deepEqual(ref, f.reference); assert.equal(options.preparePrimary, true); assert.equal(owner.identity.person_id, person);
    report.installed_cpu_speech = { status: "passed" }; } } });
  assert.equal(cpu, 1); assert.equal(report.counters.identity_creates, 1); assert.equal(report.counters.normal_exit_dispatches, 1);
  assert.equal(report.application_output_completion.complete, true);
  assert.deepEqual(report.background_window_observations.map(({ phase, visible }) => ({ phase, visible })),
    [{ phase: "cdp_ready", visible: false }, { phase: "identity_confirmed", visible: false }]);
  await assert.rejects(runFreshCpu(context, null, fresh, null, { nativeApi }), /EEXIST/);
  assert.equal(report.counters.identity_creates, 1);
});
