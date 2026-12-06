import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtemp, mkdir, readFile, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join, resolve, sep } from "node:path";
import test from "node:test";
import { inspectA09ManagedSource, parseArguments, prepareAndAwaitA09Target, prepareSession, releaseSlot, validateA09LineageFresh,
  validateA09LineageStep, validateA09StagedTarget, validateCommit } from "./verify-internal-release-update.mjs";

const a07 = ["c35615da9dfb2055ee94f7a24f94f3ed09345c1f2b05c1a3cad753930cdb9730",
  "12fba956c40534cbd0499a8e787952cb6f9b3e7cff74d9062e721b656fe86737",
  "181c2076191adac3d6d545c436bca4d198f65518d1bc1c917a2e5789620e7be0",
  "yichen-internal-0.1.0-20261101-a07", 959048517];
const a08 = ["f402a63ede9a9832020692912bdd34073e6fcd06e00096a83f6103d254466bb8",
  "3d7a708d712a43f8368c753188fa55ccfdf3c7c9ed44f83ef3d939c052711fea",
  "11d81a9bba968299f53eed5e794989ab2ad36a7c49bd3cf8bcbd1e7b63b69d7d",
  "yichen-internal-0.1.1-20261103-a08", 963865416];
const a09 = ["d5a7768eb80e1409a0f67dd74fdaec5e9dc094e71ce88222a78a8e76e1eece73",
  "d2f50a55a90c6d0a50ebb157021db44e03786a5ae12a83a3f97584963b50dd0b",
  "7b8bf842eab37a7279cd75b90d162c077d745f5365d5b7d7bb1fadb64e79f9f0",
  "yichen-internal-0.1.1-20261103-a09", 963848716];
const companion = { file_suffix: ".cpu-data.zip", length: 2269856480, sha256: "8fbb62e34562cfcf8df62a77cc50fe9f7cb5787dc0fd1d33169f87e6b88462dd" };
const sha = "b".repeat(64), session = ["c".repeat(64), "d".repeat(64)], target = "e".repeat(64);
const owner = { person_id: "1".repeat(64), device_id: "2".repeat(32), workspace_id: "3".repeat(32), account_name_sha256: "4".repeat(64) };
const digest = (bytes) => createHash("sha256").update(bytes).digest("hex");
const naturalExit = { code: 0, signal: null };
const ack = { kind: "acknowledged", accepted: true };
const installerPath = (workspace, release) => join(workspace, "build", release[3] + (release === a09 ? "-a02" : "") + "-setup.exe");
const args = ["--execute-reviewed-update", "--short-slots", "--reproduce-a09-history", "--fresh-receipt-sha256", sha,
  "--fresh-receipt", ".validation/u/fresh/receipt.json", "--baseline-build-id", a09[0], "--baseline-manifest-sha256", a09[1],
  "--candidate-root", "build/v2", "--installer", "build/v2.exe", "--expected-build-id", target, "--expected-manifest-sha256", sha,
  "--expected-installer-sha256", sha, "--evidence-root", ".validation/u/v2"];

function pathFixture(workspace = resolve("fixture-a09-lineage")) {
  const lineage = join(workspace, ".validation", "u"), fixtureRoot = join(lineage, "fresh");
  const installation = join(fixtureRoot, "installed-baseline");
  return { workspace, lineage, fixtureRoot, installation, data: join(installation, "data"), freshReceipt: join(fixtureRoot, "receipt.json") };
}

function freshFixture(paths) {
  return { schema_version: 1, kind: "internal_release_fresh_acceptance", status: "passed", release_role: "update",
    build_id: a07[0], manifest_sha256: a07[1], installer_sha256: a07[2], installer: installerPath(paths.workspace, a07),
    candidate: join(paths.workspace, "build", a07[3]), installed_program: paths.installation, temporary_root: null,
    application_starts: 0, automatic_retries: 0, old_data_inherited: false,
    steps: ["fresh-install", "existing-target-refusal", "installed-inventory"].map((name, index) => ({
      name, pid: index + 1, natural_exit_code: index === 1 ? 2 : 0,
      started_at_utc: "2026-11-07T06:00:0" + index * 2 + "Z", exited_at_utc: "2026-11-07T06:00:0" + (index * 2 + 1) + "Z",
    })) };
}

function outputCompletion(pid) {
  const lane = { readable_present: true, readable_end: true, readable_close: true, writer_present: true,
    writer_finish: true, writer_close: true, bytes_observed: 0, readable_error: null, writer_error: null };
  return { schema_version: 1, kind: "owned_child_completion", pid, child_exit: naturalExit, child_close: naturalExit,
    spawn_error: null, child_error: null, first_failure: null, missing_facts: [], complete: true, timed_out: false, stdout: lane, stderr: lane };
}

function stageFixture(base, index, fresh, prior = null) {
  const first = index === 0, source = first ? a07 : a08, targetRelease = first ? a08 : a09, name = first ? "a08" : "a09";
  const root = join(base.lineage, name), backup = join(root, "backup");
  const paths = { ...base, root, backup, candidate: join(base.workspace, "build", targetRelease[3]),
    installer: installerPath(base.workspace, targetRelease), receipt: join(backup, "installer-preview.json"),
    result: join(backup, "installer-result.json"), started: join(backup, "installer-result.started.json") };
  const program = first ? paths.installation : releaseSlot(paths.installation, source[0], 1);
  const targetProgram = releaseSlot(paths.installation, targetRelease[0], 1);
  const previous = prior ?? { schema_version: 1, installation_root: paths.installation, data_root: paths.data, base_build_id: a07[0],
    active_build_id: null, previous_build_id: null, session_id: session[index] };
  const descriptor = { ...previous, session_id: session[index], active_build_id: targetRelease[0], previous_build_id: previous.active_build_id };
  const journalPath = join(backup, "yichen-upgrade-" + session[index], "maintenance-journal.json");
  const preview = { schema_version: 1, ready: true, scope: "whole_release_program_only",
    installation_layout: first ? "flat_default_data" : "managed_activation", activation: prior, installation_root: paths.installation,
    resource_root: program, data_root: paths.data, backup_root: backup, current_build_id: source[0], candidate_build_id: targetRelease[0],
    candidate_root: join(base.workspace, "synthetic-unpacked-original-installer-" + name) };
  const attempt = { schema_version: 1, outcome: "uncertain", phase: null, current_build_id: source[0], candidate_build_id: targetRelease[0],
    session_id: session[index], journal_path: journalPath };
  const result = { ...attempt, outcome: "committed", phase: "activated_without_data_migration", active_build_id: targetRelease[0],
    error_code: null, error: null, application_started: true, authenticated_owner_readback_performed: false };
  const journal = { schema_version: 2, phase: result.phase, error_code: null, owner_validation: null,
    inventory_sha256: digest("{}"), activation: { previous, candidate: descriptor },
    request: { session_id: session[index], expected_build_id: targetRelease[0], installation_root: paths.installation,
      program_root: program, data_root: paths.data, backup_root: backup, candidate_root: preview.candidate_root },
    program_only_validation: { scope: first ? "whole_release_program_only_deferred_empty_meme_initialization"
      : "whole_release_program_only_no_data_migration", data_snapshot_unchanged: true, owner_contracts_unchanged: !first,
    authenticated_owner_readback_performed: false } };
  if (first) journal.read_only_inspection = { schema_version: 1, read_only: true, supported: true, block_reasons: [],
    deferred_empty_meme_initialization: { schema_version: 1, scope: "a07_empty_meme_catalog_schema_0_to_1",
      source_build_id: a07[0], source_schema_version: 0, target_schema_version: 1, supported: true, block_reasons: [],
      identity_catalog: { path: "identities/catalog.json", sha256: sha, size_bytes: 10 },
      libraries: [{ person_id: owner.person_id, path: "sidecars/beichen/" + owner.person_id + "/meme_library/catalog.sqlite3", status: "absent" }] } };
  const baseline = { pid: 101 + 10 * index, executable: join(program, "yichen.exe"), creation_ticks_utc: String(101 + 10 * index) };
  const updated = { pid: 105 + 10 * index, executable: join(targetProgram, "yichen.exe"), creation_ticks_utc: String(105 + 10 * index) };
  const installerPid = 103 + 10 * index;
  const probeReady = { status: "pinned", ...updated }, probeExit = { status: "exited", pid: updated.pid, natural_exit_code: 0, timed_out: false };
  const receipt = { schema_version: 1, kind: "internal_release_a09_lineage_step", lineage_step: name, status: "passed", release_role: "update",
    counters: { original_update_attempts: 1, business_retries: 0, model_calls_issued: 0, identity_creates: first ? 1 : 0 },
    lineage_identity: owner, input_receipts: { fresh }, installation: paths.installation, data: paths.data, backup_root: backup, evidence: root,
    candidate: paths.candidate, input_installer: paths.installer, seals: { baseline_build: source[0], baseline_manifest_sha256: source[1],
      candidate_build: targetRelease[0], candidate_manifest_sha256: targetRelease[1], installer_sha256: targetRelease[2] },
    installer_declaration: { length: targetRelease[4], cpu_data_companion: companion }, preview, attempt, commit: result,
    baseline_process: baseline, updated_process: updated, processes: [{ pid: installerPid, executable: paths.installer, exit: naturalExit },
      { pid: baseline.pid, executable: baseline.executable, exit: naturalExit }],
    native_readback: { build_id: targetRelease[0], same_person: true, same_device: true, device_created: false,
      personal_workspace_id: owner.workspace_id, program_root: targetProgram, data_root: paths.data },
    baseline_exit_acknowledgement: ack, probe_exit_acknowledgement: ack,
    baseline_natural_exit: naturalExit, probe_natural_exit: probeExit,
    backup_readback: { "old-program": { files: 1 }, "old-data": { files: 1 } },
    baseline_output_completion: outputCompletion(baseline.pid), installer_output_completion: outputCompletion(installerPid),
    transaction_proof: { inventory_sha256: journal.inventory_sha256, data_snapshot_unchanged: true } };
  const label = "actual-a02-exe-update";
  const launch = { schema_version: 1, kind: "planned_original_installer_launch", scope: "actual_nsis_update_not_diagnostic_preview",
    executable: paths.installer, cwd: paths.workspace, expected_candidate_build_id: targetRelease[0], declared_installer_sha256: targetRelease[2],
    declared_companion: companion, recorded_before_spawn: true,
    args: ["/S", "/UPDATE", "/TARGET=" + paths.installation, "/BACKUP=" + backup, "/RECEIPT=" + paths.receipt, "/RESULT=" + paths.result,
      "/CONFIRMUPDATE", "/DIAGNOSTIC=" + join(root, label + ".installer-diagnostic.ini")],
    files: [{ path: paths.installer, length: targetRelease[4] }, { path: paths.installer + ".json", length: 100 },
      { path: paths.installer + ".cpu-data.zip", length: companion.length }] };
  const observed = { schema_version: 1, kind: "original_installer_process_observation", process_lifecycle_only: true,
    business_verdict_changed: false, pid: installerPid, executable: paths.installer };
  const exit = { ...observed, event: "process-exit", facts: naturalExit };
  const output = { ...observed, event: "output-completion", facts: receipt.installer_output_completion };
  const files = { attempt: paths.started, receipt: join(root, "receipt.json"), preview: paths.receipt, result: paths.result, journal: journalPath,
    descriptor: join(root, "selected-active-release.json"), launch: join(root, label + ".launch.json"),
    exit: join(root, label + ".process-exit.json"), output: join(root, label + ".output-completion.json"),
    probeReady: join(root, "updated-a02.watch-ready.json"), probeExit: join(root, "updated-a02.watch-result.json") };
  return { paths, files, evidence: { receipt, preview, attempt, result, journal, descriptor, launch, exit, output, probeReady, probeExit } };
}

test("exact a09 reproduction CLI rejects the old managed route, missing pins and other source builds", async () => {
  assert.equal(parseArguments(args).reproduceA09History, true);
  assert.equal(parseArguments([...args, "--lineage-temporary-root", "some-reviewed-temp"]).lineageTemporaryRoot, "some-reviewed-temp");
  for (const bad of [
    args.filter((arg) => arg !== "--short-slots"),
    args.filter((arg) => arg !== "--reproduce-a09-history"),
    args.map((arg) => arg === a09[0] ? a08[0] : arg),
    args.map((arg) => arg === a09[1] ? a08[1] : arg),
    [...args, "--managed-source"],
    [...args, "--owner-hooks", "tools/verify/internal-release-owner-readback.mjs"],
  ]) assert.throws(() => parseArguments(bad), /arguments_invalid/);
  await assert.rejects(prepareSession({ expected: { startupProtocol: 2, baselineBuildId: a09[0], baselineManifestSha256: a09[1],
    a09History: { path: "some-untrusted-history", sha256: sha } } }), /a09_lineage_authority_missing/);
});

test("a07 fresh must be the exact original verified EXE on the new owned root", () => {
  const paths = pathFixture(), fresh = freshFixture(paths);
  validateA09LineageFresh(fresh, paths);
  for (const changed of [
    { ...fresh, status: "HOLD_failed_or_unknown_no_replay" },
    { ...fresh, application_starts: 1 },
    { ...fresh, installer: installerPath(paths.workspace, a08) },
    { ...fresh, installer_sha256: sha },
    { ...fresh, installed_program: resolve(paths.lineage, "other-installation") },
    { ...fresh, steps: [fresh.steps[0], fresh.steps[2], fresh.steps[1]] },
  ]) assert.throws(() => validateA09LineageFresh(changed, paths), /lineage_fresh_invalid/);
});

test("only two ordered commits from their original exact installers and same owner can establish a09", () => {
  const paths = pathFixture(), fresh = { path: paths.freshReceipt, sha256: sha };
  const stepA08 = stageFixture(paths, 0, fresh);
  const prior = validateA09LineageStep(stepA08.evidence, stepA08.paths, fresh);
  const stepA09 = stageFixture(paths, 1, fresh, prior.descriptor);
  const last = validateA09LineageStep(stepA09.evidence, stepA09.paths, fresh, prior);
  assert.equal(last.descriptor.base_build_id, a07[0]);
  assert.equal(last.descriptor.active_build_id, a09[0]);
  assert.equal(last.descriptor.previous_build_id, a08[0]);
  assert.deepEqual(last.owner, owner);
  for (const change of [
    (e) => { e.receipt.kind = "internal_release_managed_notebook_update"; },
    (e) => { e.receipt.status = "HOLD_failed_or_unknown_no_replay"; },
    (e) => { e.receipt.counters.identity_creates = 1; },
    (e) => { e.receipt.lineage_identity.workspace_id = "9".repeat(32); },
    (e) => { e.journal.activation.previous = { ...e.journal.activation.previous, session_id: sha }; },
    (e) => { e.descriptor.previous_build_id = null; },
    (e) => { e.journal.request.program_root = stepA09.paths.installation; },
    (e) => { e.launch.declared_companion = null; },
    (e) => { e.launch.args = e.launch.args.slice(0, -1); },
    (e) => { e.exit.pid++; },
    (e) => { e.output.facts.stdout.readable_end = false; },
    (e) => { e.probeReady.creation_ticks_utc = "999"; },
    (e) => { e.receipt.probe_exit_acknowledgement = null; },
    (e) => { e.receipt.backup_readback["old-data"].files = 0; },
  ]) {
    const changed = structuredClone(stepA09.evidence); change(changed);
    assert.throws(() => validateA09LineageStep(changed, stepA09.paths, fresh, prior), /internal_update\./);
  }
  assert.throws(() => validateA09LineageStep(stepA08.evidence, stepA08.paths, fresh, prior), /step_not_settled/);
  const notEmpty = structuredClone(stepA08.evidence);
  notEmpty.journal.read_only_inspection.deferred_empty_meme_initialization.libraries[0].status = "nonempty";
  assert.throws(() => validateA09LineageStep(notEmpty, stepA08.paths, fresh), /deferred_empty_meme_evidence_invalid/);
});

test("short-slot commit for a09 managed history cannot collapse to flat or skip the a08 predecessor", () => {
  const base = pathFixture(), paths = { ...base, backup: join(base.lineage, "v2", "backup") };
  const source = releaseSlot(paths.installation, a09[0], 1), sid = "a".repeat(64);
  const previous = { schema_version: 1, installation_root: paths.installation, data_root: paths.data, base_build_id: a07[0],
    active_build_id: a09[0], previous_build_id: a08[0], session_id: session[1] };
  const candidate = { ...previous, schema_version: 2, active_build_id: target, previous_build_id: a09[0], session_id: sid };
  const expected = { startupProtocol: 2, baselineBuildId: a09[0], baselineManifestSha256: a09[1],
    a09History: { path: join(base.lineage, "a09-managed-history.json"), sha256: sha }, sourceActivation: previous,
    installationBaseBuildId: a07[0], sourceProgramRoot: source, sourceDescriptorSha256: sha,
    buildId: target, ownerCatalogTransition: "a09_20261106_short_slot_declaration" };
  const plan = { candidate_root: join(paths.workspace, "unpacked-v2") };
  const locator = { session_id: sid, journal_path: join(paths.backup, "yichen-upgrade-" + sid, "maintenance-journal.json") };
  const result = { schema_version: 1, outcome: "committed", phase: "activated_without_data_migration", current_build_id: a09[0],
    candidate_build_id: target, active_build_id: target, ...locator, error: null, error_code: null, application_started: true,
    authenticated_owner_readback_performed: false };
  const journal = { schema_version: 3, phase: result.phase, error_code: null, owner_validation: null, inventory_sha256: sha,
    request: { ...locator, expected_build_id: target, installation_root: paths.installation, data_root: paths.data, backup_root: paths.backup,
      program_root: source, candidate_root: plan.candidate_root }, activation: { previous, candidate },
    root_handoff: { descriptor_sha256: sha, launcher_dacl: Array(32).fill(1) },
    program_only_validation: { scope: "whole_release_program_only_reviewed_a09_short_slots", data_snapshot_unchanged: true,
      owner_contracts_unchanged: false, authenticated_owner_readback_performed: false },
    read_only_inspection: { schema_version: 1, read_only: true, supported: true, block_reasons: [] } };
  assert.equal(validateCommit(result, journal, candidate, plan, locator, paths, expected), releaseSlot(paths.installation, target, 2));
  const wrong = { ...previous, previous_build_id: null };
  assert.throws(() => validateCommit(result, { ...journal, activation: { previous: wrong, candidate } }, candidate, plan, locator, paths,
    { ...expected, sourceActivation: wrong }), /short_handoff_proof_invalid/);
});

test("the on-disk history refuses changed raw selector bytes and changed transaction evidence", async (t) => {
  const parent = await realpath(tmpdir()), workspace = await mkdtemp(join(parent, "a09-acceptance-"));
  t.after(async () => {
    assert.ok((await realpath(workspace)).startsWith(parent + sep));
    await rm(workspace, { recursive: true, force: true });
  });
  const paths = pathFixture(workspace), counters = { path_lstat_calls: 0, path_realpath_calls: 0, json_reads: 0, file_sha256_calls: 0, byte_sha256_calls: 0 };
  await mkdir(paths.data, { recursive: true });
  const save = async (path, value) => {
    const bytes = Buffer.from(JSON.stringify(value));
    await mkdir(dirname(path), { recursive: true });
    await writeFile(path, bytes);
    return { path, sha256: digest(bytes) };
  };
  const fresh = freshFixture(paths), freshReference = await save(paths.freshReceipt, fresh);
  for (const step of fresh.steps) {
    await save(join(paths.fixtureRoot, step.name + ".started.json"), { pid: step.pid, started_at_utc: step.started_at_utc });
    await save(join(paths.fixtureRoot, step.name + ".exit.json"), step);
  }
  const first = stageFixture(paths, 0, freshReference), second = stageFixture(paths, 1, freshReference, first.evidence.descriptor);
  const steps = [];
  for (const stage of [first, second]) {
    const refs = { descriptor: await save(stage.files.descriptor, stage.evidence.descriptor) };
    stage.evidence.receipt.lineage_selected_descriptor = refs.descriptor;
    for (const [key, path] of Object.entries(stage.files)) if (key !== "descriptor") refs[key] = await save(path, stage.evidence[key]);
    await save(join(dirname(stage.files.journal), "backup-inventory.json"), {});
    steps.push(refs);
  }
  const history = await save(join(paths.lineage, "a09-managed-history.json"), { schema_version: 1,
    kind: "internal_release_a09_reproduced_managed_history", status: "passed", fresh: freshReference, steps, owner });
  const selector = join(paths.installation, "active-release.json");
  await save(selector, { ...second.evidence.descriptor, active_build_id: target });
  const check = () => inspectA09ManagedSource(workspace, paths, { value: fresh, reference: freshReference }, history, counters);
  await assert.rejects(check(), /managed_evidence_changed/);
  await save(selector, second.evidence.descriptor);
  await save(second.files.exit, { ...second.evidence.exit, pid: 9999 });
  await assert.rejects(check(), /managed_evidence_changed/);
});

test("staged mode validates original fresh before any callback and starts without a fake v2 target", { skip: process.platform !== "win32" }, async (t) => {
  const parent = await realpath(tmpdir()), workspace = await mkdtemp(join(parent, "a09-staged-"));
  t.after(async () => {
    assert.ok((await realpath(workspace)).startsWith(parent + sep));
    await rm(workspace, { recursive: true, force: true });
  });
  const paths = pathFixture(workspace), fresh = freshFixture(paths), bytes = JSON.stringify(fresh);
  await mkdir(paths.installation, { recursive: true });
  await writeFile(paths.freshReceipt, bytes);
  for (const step of fresh.steps) {
    await writeFile(join(paths.fixtureRoot, step.name + ".started.json"), JSON.stringify({ pid: step.pid, started_at_utc: step.started_at_utc }));
    await writeFile(join(paths.fixtureRoot, step.name + ".exit.json"), JSON.stringify(step));
  }
  const source = { freshReceipt: paths.freshReceipt, freshReceiptSha256: digest(bytes), evidenceRoot: join(paths.lineage, "v2") };
  let callback = null;
  const stages = { beforeStep() { assert.fail("No app or update step may run in this fixture"); },
    onSettled(value) { callback = value; throw new Error("stopped_in_test_before_any_step"); },
    awaitTarget() { assert.fail("A missing A08/A09 commit must not reach the wait boundary"); } };
  await assert.rejects(prepareAndAwaitA09Target(workspace, { ...source, sourceActivation: {} }, stages), /staged_arguments_invalid/);
  await assert.rejects(prepareAndAwaitA09Target(workspace, { ...source, freshReceiptSha256: sha }, stages), /managed_evidence_changed/);
  assert.equal(callback, null);
  await assert.rejects(prepareAndAwaitA09Target(workspace, source, stages), /stopped_in_test/);
  assert.deepEqual(callback, { label: "a07", references: { receipt: { path: paths.freshReceipt, sha256: source.freshReceiptSha256 } } });
  const claim = JSON.parse(await readFile(join(paths.lineage, "a09-lineage-attempt.claim.json"), "utf8"));
  assert.deepEqual(Object.keys(claim).sort(), ["automatic_reclaim_permitted", "final_evidence_root", "fresh", "kind", "schema_version"]);
  assert.equal(claim.final_evidence_root, source.evidenceRoot);
});

test("the staged final target accepts only explicit build-owned seal fields, never an authority or alternate root", () => {
  const { workspace } = pathFixture(), proposed = { candidateRoot: "build/v2", installer: "build/v2.exe",
    buildId: target, manifestSha256: sha, installerSha256: sha };
  assert.deepEqual(validateA09StagedTarget(proposed, workspace), proposed);
  for (const invalid of [null, { ...proposed, sourceActivation: {} }, { ...proposed, account: "not-admitted" },
    { ...proposed, evidenceRoot: ".validation/old" }, { ...proposed, buildId: a09[0] },
    { ...proposed, installer: ".validation/not-a-release" }, { ...proposed, manifestSha256: "unsealed" }])
    assert.throws(() => validateA09StagedTarget(invalid, workspace), /staged_target_invalid/);
});
