import assert from "node:assert/strict";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { dirname, join, resolve, sep } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { continueOriginalCommitObservation, INSTALLER_OBSERVATION_BUDGETS, observeCommit } from "./verify-internal-release-update.mjs";

const workspace = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const timeout = () => Object.assign(new Error("internal_update.observation_unknown"), { gateCode: "internal_update.observation_unknown" });
async function fixture(t) {
  const root = await mkdtemp(join(workspace, ".validation/original-late-observer-unit-"));
  t.after(async () => { assert.ok(resolve(root).startsWith(resolve(workspace, ".validation") + sep)); await rm(root, { recursive: true }); });
  const row = { pid: 321, executable: join(root, "inert-installer.exe") };
  const owner = { marker: "retained-original-private-test-state" };
  const context = { prepared: true, phase: "original_commit_observation_started", passphrase: "test-only-not-persisted-passphrase",
    paths: { root, installer: row.executable, result: join(root, "result.json") },
    ownerHookContext: { ownerState: owner },
    update: { row, child: { pid: row.pid, exitCode: null, signalCode: null, killed: false },
      exit: new Promise(() => {}), completion: new Promise(() => {}), snapshotCompletion: () => ({ first_failure: null }) },
    report: { status: "running", processes: [row], counters: { original_update_attempts: 1, business_retries: 0, model_calls_issued: 0 } },
    persistProgress: async () => {}, native: { startOwned: () => assert.fail("no installer/App start"),
      normalExit: () => assert.fail("no exit while observing"), invoke: () => assert.fail("no product command") } };
  return { context, owner, hold: join(root, "original-commit-observation-first-hold.json") };
}

test("original late observer retains first immutable HOLD and original private context during only one extra 15-minute readonly window", async (t) => {
  const { context, owner, hold } = await fixture(t); let waits = 0, first;
  assert.equal(INSTALLER_OBSERVATION_BUDGETS.post_cold_commit_ms, 45 * 60_000);
  await continueOriginalCommitObservation(context, timeout(), { now: () => "2026-11-05T00:00:00Z", waitForStage: async (actual, ready, options) => {
    waits++; assert.equal(actual, context); assert.equal(actual.ownerHookContext.ownerState, owner);
    assert.equal(actual.passphrase, "test-only-not-persisted-passphrase");
    assert.equal(options.timeoutMs, 15 * 60_000); assert.equal(options.evidenceFirst, true);
    assert.equal(options.earlyExitCode, "internal_update.installer_ended_before_result");
    assert.equal(await ready(), false);
    first = await readFile(hold, "utf8");
    assert.equal(JSON.parse(first).status, "HOLD_failed_or_unknown_no_replay");
    assert.equal(JSON.parse(first).failure.code, "internal_update.observation_unknown");
    assert.equal(first.includes(context.passphrase), false); assert.equal(first.includes(owner.marker), false);
    await writeFile(context.paths.result, "synthetic readiness only, never validated as a commit");
    assert.equal(await ready(), true);
  } });
  assert.equal(waits, 1); assert.equal(context.ownerHookContext.ownerState, owner);
  assert.equal(context.report.late_original_commit_observation.total_post_cold_observer_bound_ms, 60 * 60_000);
  assert.equal(context.report.late_original_commit_observation.status, "terminal_evidence_available_not_yet_validated");
  assert.equal(context.report.commit, undefined); assert.equal(context.report.owner_readback, undefined);
  assert.equal(context.report.installed_cpu_speech, undefined);
  assert.equal(await readFile(hold, "utf8"), first);
  await assert.rejects(continueOriginalCommitObservation(context, timeout()), /not_owned_or_live/);
});

test("original late observer refuses an unrelated error, ended/replaced/unowned child, lost credentials or observation corruption without a late wait", async (t) => {
  for (const mode of ["unrelated", "phase", "missing-passphrase", "replaced-pid", "row-exit", "child-exit", "killed", "unowned-row", "wrong-installer", "pipe-failure"]) {
    const { context, hold } = await fixture(t); let waits = 0;
    let error = timeout();
    if (mode === "unrelated") error = Object.assign(new Error("known_early_exit"), { gateCode: "known_early_exit" });
    if (mode === "phase") context.phase = "completed";
    if (mode === "missing-passphrase") context.passphrase = undefined;
    if (mode === "replaced-pid") context.update.child.pid++;
    if (mode === "row-exit") context.update.row.exit = { code: 0, signal: null };
    if (mode === "child-exit") context.update.child.exitCode = 0;
    if (mode === "killed") context.update.child.killed = true;
    if (mode === "unowned-row") context.report.processes = [structuredClone(context.update.row)];
    if (mode === "wrong-installer") context.paths.installer = join(context.paths.root, "other.exe");
    if (mode === "pipe-failure") context.update.snapshotCompletion = () => ({ first_failure: { stage: "stderr.readable" } });
    await assert.rejects(continueOriginalCommitObservation(context, error, { waitForStage: async () => { waits++; } }));
    assert.equal(waits, 0);
    await assert.rejects(readFile(hold), { code: "ENOENT" });
  }
});

test("original late observer leaves second timeout or early original exit HOLD with no replay and never overwrites an existing first HOLD", async (t) => {
  for (const mode of ["timeout", "early-exit", "preexisting-hold"]) {
    const { context, hold } = await fixture(t); let waits = 0;
    if (mode === "preexisting-hold") await writeFile(hold, "immutable old observation");
    const final = mode === "early-exit" ? Object.assign(new Error("internal_update.installer_ended_before_result"),
      { gateCode: "internal_update.installer_ended_before_result" }) : timeout();
    await assert.rejects(continueOriginalCommitObservation(context, timeout(), { waitForStage: async () => { waits++; throw final; } }));
    assert.equal(waits, mode === "preexisting-hold" ? 0 : 1);
    if (mode === "preexisting-hold") assert.equal(await readFile(hold, "utf8"), "immutable old observation");
    else {
      assert.equal(context.report.status, "HOLD_failed_or_unknown_no_replay");
      assert.equal(context.report.late_original_commit_observation.status, "unresolved_no_replay");
      assert.equal(context.report.counters.original_update_attempts, 1); assert.equal(context.report.counters.business_retries, 0);
    }
    await assert.rejects(continueOriginalCommitObservation(context, timeout()), /not_owned_or_live/);
  }
});

test("late readiness still enters the existing full commit validator and cannot reach owner-after on an unbound result", async (t) => {
  const { context, hold } = await fixture(t); let clock = 0, pauses = 0;
  t.mock.method(Date, "now", () => clock);
  context.phase = "baseline_closed_waiting_commit";
  context.expected = { baselineBuildId: "a".repeat(64), buildId: "b".repeat(64) };
  context.locator = { session_id: "c".repeat(64) };
  context.check = async (_name, action) => action();
  context.native.delay = async () => {
    pauses++;
    if (pauses === 1) clock = 45 * 60_000;
    else await writeFile(context.paths.result, JSON.stringify({ schema_version: 1, outcome: "committed", phase: "activated_without_data_migration",
      session_id: "f".repeat(64) }));
  };
  context.hooks = { afterUpgrade: () => assert.fail("unvalidated original result must never reach owner-after") };
  await assert.rejects(observeCommit(context), /installer_result_binding_invalid/);
  assert.equal(pauses, 2);
  assert.equal(context.phase, "committed_result_readback_started");
  assert.equal(context.report.commit, undefined); assert.equal(context.report.installed_cpu_speech, undefined);
  assert.equal(JSON.parse(await readFile(hold, "utf8")).failure.code, "internal_update.observation_unknown");
});
