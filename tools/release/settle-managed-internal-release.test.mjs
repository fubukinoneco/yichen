import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { dirname, join, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";
import test from "node:test";
import { collectLateTerminal, settleManaged, validateLateAppExit, validateOriginalHold, zeroBusinessCounters } from "./settle-managed-internal-release.mjs";

// Inert stored metadata and two tiny backup files, not an installation or owner session.
const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const BASE = "c35615da9dfb2055ee94f7a24f94f3ed09345c1f2b05c1a3cad753930cdb9730";
const SOURCE = "f402a63ede9a9832020692912bdd34073e6fcd06e00096a83f6103d254466bb8";
const SOURCE_SHA = "3d7a708d712a43f8368c753188fa55ccfdf3c7c9ed44f83ef3d939c052711fea";
const TARGET = "d5a7768eb80e1409a0f67dd74fdaec5e9dc094e71ce88222a78a8e76e1eece73";
const SID = "d".repeat(64), hash = (bytes) => createHash("sha256").update(bytes).digest("hex");
const output = () => ({ complete: true, timed_out: false, missing_facts: [], child_exit: { code: 0, signal: null },
  child_close: { code: 0, signal: null }, ...Object.fromEntries(["stdout", "stderr"].map((name) => [name, {
    ...Object.fromEntries(["readable_present", "readable_end", "readable_close", "writer_present", "writer_finish", "writer_close"].map((key) => [key, true])),
    readable_error: null, writer_error: null }])) });

async function fixture(t) {
  const parent = join(ROOT, ".tmp"); await mkdir(parent, { recursive: true });
  const workspace = await mkdtemp(join(parent, "late-terminal-fixture-"));
  t.after(async () => { assert.ok(workspace.startsWith(parent + sep)); await rm(workspace, { recursive: true, force: true }); });
  const run = join(workspace, ".validation/original"), exitRoot = join(workspace, ".validation/exit-a02");
  const installation = join(workspace, ".validation/installed"), data = join(installation, "data"), backup = join(run, "backup");
  const session = join(backup, `yichen-upgrade-${SID}`), installer = join(workspace, "build/inert.exe");
  const save = async (path, value) => { await mkdir(dirname(path), { recursive: true });
    const bytes = JSON.stringify(value); await writeFile(path, bytes); return { path, sha256: hash(bytes) }; };
  const previous = { schema_version: 1, installation_root: installation, data_root: data, base_build_id: BASE,
    active_build_id: SOURCE, previous_build_id: null, session_id: "e".repeat(64) };
  const current = { ...previous, active_build_id: TARGET, previous_build_id: SOURCE, session_id: SID };
  const plan = { schema_version: 1, ready: true, scope: "whole_release_program_only", installation_layout: "managed_activation",
    activation: previous, installation_root: installation, resource_root: join(installation, "releases", SOURCE), data_root: data,
    backup_root: backup, current_build_id: SOURCE, candidate_build_id: TARGET, candidate_root: join(workspace, "build/private-payload") };
  const attempt = { schema_version: 1, outcome: "uncertain", phase: null, session_id: SID,
    current_build_id: SOURCE, candidate_build_id: TARGET, journal_path: join(session, "maintenance-journal.json") };
  const commit = { schema_version: 1, outcome: "committed", phase: "activated_without_data_migration", current_build_id: SOURCE,
    candidate_build_id: TARGET, active_build_id: TARGET, session_id: SID, journal_path: attempt.journal_path,
    error: null, error_code: null, application_started: true, authenticated_owner_readback_performed: false };
  const inventory = { program: [], data: [], program_directories: [], data_directories: [] };
  for (const [kind, dir] of [["program", "old-program"], ["data", "old-data"]]) {
    const bytes = Buffer.from(`inert-${kind}`), path = join(session, dir, "sample.bin");
    await mkdir(dirname(path), { recursive: true }); await writeFile(path, bytes);
    inventory[kind].push({ path: "sample.bin", size_bytes: bytes.length, sha256: hash(bytes) });
  }
  const inventoryRef = await save(join(session, "backup-inventory.json"), inventory);
  const journal = { schema_version: 2, phase: commit.phase, error_code: null, inventory_sha256: inventoryRef.sha256, owner_validation: null,
    program_only_validation: { scope: "whole_release_program_only_no_data_migration", data_snapshot_unchanged: true,
      owner_contracts_unchanged: true, authenticated_owner_readback_performed: false },
    request: { session_id: SID, expected_build_id: TARGET, installation_root: installation, program_root: plan.resource_root,
      data_root: data, backup_root: backup, candidate_root: plan.candidate_root }, activation: { previous, candidate: current } };
  const target = { pid: 321, executable: join(installation, "releases", TARGET, "yichen.exe"), creation_ticks_utc: "1234567890" };
  const manifest = await save(join(dirname(target.executable), "yichen-release-manifest.json"), {
    build_id: TARGET, program_files: [{ path: "yichen.exe", sha256: hash("inert-binary") }] });
  const original = { schema_version: 1, kind: "internal_release_managed_notebook_update", status: "HOLD_failed_or_unknown_no_replay",
    stage: "original_commit_observation_started", failure: { code: "internal_update.observation_unknown" }, commit: null,
    installation, data, backup_root: backup, input_installer: installer, preview: plan, attempt,
    seals: { baseline_build: SOURCE, baseline_manifest_sha256: SOURCE_SHA, candidate_build: TARGET,
      candidate_manifest_sha256: manifest.sha256, installer_sha256: "a".repeat(64) },
    managed_source: { installation_base_build_id: BASE, source_activation: previous },
    persistent_catalog: { transition_scope: "same_contract", source_target_equal: true },
    managed_registration: { identity_count_after: 2, person_id: "b".repeat(64) }, managed_notebook: { before: { inert: true } },
    counters: { original_update_attempts: 1, identity_creates: 1, notebook_commits: 1, business_retries: 0, model_calls_issued: 0 },
    baseline_natural_exit: { code: 0, signal: null }, baseline_exit_acknowledgement: { kind: "acknowledged", accepted: true },
    processes: [{ pid: 123, executable: installer, exit: null }] };
  const originalRef = await save(join(run, "receipt.json"), original);
  await save(join(backup, "installer-preview.json"), plan); await save(join(backup, "installer-result.started.json"), attempt);
  await save(join(backup, "installer-result.json"), commit); await save(attempt.journal_path, journal);
  await save(join(installation, "active-release.json"), current);
  for (const [event, file, facts] of [["process-exit", "process-exit", { code: 0, signal: null }], ["output-completion", "output-completion", output()]]) {
    await save(join(run, `actual-a02-exe-update.${file}.json`), { kind: "original_installer_process_observation", event,
      pid: 123, executable: installer, business_verdict_changed: false, facts });
  }
  const app = { schema_version: 1, kind: "internal_release_managed_late_app_normal_exit", status: "passed", original_hold: originalRef,
    session_id: SID, target_process: target, normal_exit_dispatches: 1, identity_login_calls: 0, original_hold_unchanged: true,
    authenticated_owner_readback_performed: false, original_controller_stdout_eof_observed: false,
    exit_acknowledgement: { kind: "acknowledged", accepted: true }, natural_exit: { status: "exited", pid: target.pid, natural_exit_code: 0, timed_out: false },
    installed_binding: { source: "sealed_installed_manifest_and_executable_plus_exact_os_process", build_id: TARGET,
      program_root: dirname(target.executable), installation_root: installation, data_root: data, manifest, executable_sha256: hash("inert-binary") },
    auth_observation: { phase: "locked", identity_count: 2, data_binding: { person_id: original.managed_registration.person_id,
      package_path: join(data, "identities", original.managed_registration.person_id, "formal.yid") } } };
  app.corrected_readonly_auth_required_observation = await save(join(workspace, ".validation/exit-a01/receipt.json"), {
    status: "HOLD_failed_or_unknown_no_replay", normal_exit_dispatches: 0, original_hold: originalRef, target_process: target,
    failure: { command: "desktop.version_maintenance", native_code: "identity.authentication_required" }, commands: [{ command: "desktop.version_maintenance" }] });
  app.claim = await save(join(workspace, ".validation", `managed-late-exit-${SID}.claim.json`), {
    kind: "one_original_managed_app_normal_exit", original_hold: originalRef, session_id: SID, target_process: target,
    evidence_root: exitRoot, automatic_reclaim_permitted: false });
  app.exit_watch_ready = await save(join(exitRoot, "late-managed-a09.watch-ready.json"), { status: "pinned", ...target });
  app.exit_watch_result = await save(join(exitRoot, "late-managed-a09.watch-result.json"), app.natural_exit);
  const appRef = await save(join(exitRoot, "receipt.json"), app);
  return { workspace, run, session, original, originalRef, app, appRef, commit, journal, save,
    options: { original: originalRef, appExit: appRef, evidenceRoot: join(workspace, ".validation/settlement") } };
}

test("late settlement reuses native transaction gates and hashes each tiny backup once without resuming the HOLD", async (t) => {
  const f = await fixture(t), before = await readFile(f.originalRef.path);
  const result = await settleManaged({ ...f.options, original: { ...f.originalRef, path: f.originalRef.path.replaceAll("\\", "/") } }, { workspace: f.workspace });
  assert.equal(result.status, "passed", JSON.stringify(result.failure));
  assert.deepEqual(result.counters, zeroBusinessCounters());
  assert.equal(result.backup_verification_counters.file_sha256_calls, 2);
  assert.equal(result.transaction_proof.previous_active_build_id, SOURCE);
  assert.equal(result.transaction_proof.installation_base_build_id, BASE);
  assert.equal(result.original_hold_changed, false);
  assert.equal(result.notebook_after_readback_performed, false);
  assert.deepEqual(await readFile(f.originalRef.path), before);
  const { commit: unrecorded, ...withoutCommit } = f.original;
  assert.equal(unrecorded, null);
  assert.doesNotThrow(() => validateOriginalHold(withoutCommit, f.run, f.workspace));
  await assert.rejects(settleManaged(f.options, { workspace: f.workspace }), /EEXIST/);
});

test("late closure rejects nonoriginal exit, incomplete EOF, noncommitted transaction and changed external pin", async (t) => {
  const f = await fixture(t), load = () => collectLateTerminal(f.originalRef, f.appRef, { workspace: f.workspace });
  const path = join(f.run, "actual-a02-exe-update.process-exit.json"), row = JSON.parse(await readFile(path));
  await f.save(path, { ...row, pid: 999 }); await assert.rejects(load(), /observation_mismatch/); await f.save(path, row);
  const outputPath = join(f.run, "actual-a02-exe-update.output-completion.json"), out = JSON.parse(await readFile(outputPath));
  await f.save(outputPath, { ...out, facts: { ...out.facts, complete: false } }); await assert.rejects(load(), /eof_incomplete/); await f.save(outputPath, out);
  await f.save(join(f.run, "backup/installer-result.json"), { ...f.commit, outcome: "blocked" });
  await assert.rejects(load(), { gateCode: "internal_update.commit_result_mismatch" });
  await assert.rejects(collectLateTerminal({ ...f.originalRef, sha256: "0".repeat(64) }, f.appRef, { workspace: f.workspace }), /pinned_metadata_changed/);
});

test("late closure never accepts a new identity, different Data, a second exit, or a promoted original HOLD", async (t) => {
  const f = await fixture(t), paths = validateOriginalHold(f.original, f.run, f.workspace).paths;
  for (const mutate of [(v) => { v.identity_login_calls = 1; }, (v) => { v.session_id = "0".repeat(64); },
    (v) => { v.auth_observation.data_binding.person_id = "0".repeat(64); }, (v) => { v.target_process.executable += ".other"; },
    (v) => { v.normal_exit_dispatches = 2; }, (v) => { v.original_controller_stdout_eof_observed = true; }]) {
    const bad = structuredClone(f.app); mutate(bad);
    assert.throws(() => validateLateAppExit(bad, f.original, f.originalRef, SID, paths),
      (error) => /^late_terminal\./.test(error.code ?? ""));
  }
  assert.throws(() => validateOriginalHold({ ...f.original, status: "passed" }, f.run, f.workspace), /exact_observation_timeout/);
});

test("backup corruption produces a new independent failed receipt, never changes original verdict or retries", async (t) => {
  const f = await fixture(t), before = await readFile(f.originalRef.path);
  await writeFile(join(f.session, "old-data/sample.bin"), "corrupted-data");
  const result = await settleManaged(f.options, { workspace: f.workspace });
  assert.equal(result.status, "HOLD_failed_or_unknown_no_replay");
  assert.equal(result.failure.code, "internal_update.backup_file_changed");
  assert.deepEqual(result.counters, zeroBusinessCounters());
  assert.deepEqual(await readFile(f.originalRef.path), before);
});
