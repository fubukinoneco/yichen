import assert from "node:assert/strict";
import test from "node:test";
import { ExitPreparationRecovery } from "../src/app/exit-preparation-recovery.js";
import { DesktopRuntimeError } from "../src/core/desktop-runtime-error.js";

test("pre-terminal failures release personal editing and the next request prepares afresh", async () => {
  const recovery = new ExitPreparationRecovery();
  let prepared = 0;
  let released = 0;
  const prepare = async () => { prepared += 1; return { release: () => { released += 1; } }; };
  const hold = await recovery.prepare(prepare);
  assert.equal(recovery.noteFailure(new DesktopRuntimeError("system_activity.workbench_busy", "trace")), false);
  recovery.finish(hold, false);
  assert.equal(released, 1);
  recovery.finish(await recovery.prepare(prepare), true);
  assert.equal(prepared, 2);
  assert.equal(released, 1, "accepted exit does not reopen editing");
});

test("irreversible shutdown retains the exact save hold across explicit retries", async () => {
  const recovery = new ExitPreparationRecovery();
  let prepared = 0;
  let released = 0;
  const prepare = async () => { prepared += 1; return { release: () => { released += 1; } }; };
  const hold = await recovery.prepare(prepare);
  assert.equal(recovery.noteFailure(new DesktopRuntimeError("interconnect.background_shutdown_pending", "trace")), true);
  recovery.finish(hold, false);
  assert.equal(released, 0);
  const retry = await recovery.prepare(prepare);
  assert.equal(retry, hold);
  assert.equal(prepared, 1, "retry must not replay the original save preparation");
  assert.equal(recovery.noteFailure(new DesktopRuntimeError("system_activity.workbench_busy", "trace")), true);
  recovery.finish(retry, false);
  recovery.finish(await recovery.prepare(prepare), true);
  assert.equal(prepared, 1);
  assert.equal(released, 0, "neither another failure nor acceptance restores business editing");
});

test("a terminal worker failure without a local hold never invents a rollback", () => {
  const recovery = new ExitPreparationRecovery();
  const error = new DesktopRuntimeError("desktop.exit_worker_failed", "trace", {
    category: "dependency_unavailable", retryability: "after_condition",
    safe_params: { terminal_shutdown_started: true },
  });
  assert.equal(recovery.noteFailure(error), true);
  recovery.finish(undefined, false);
  assert.equal(recovery.terminalPending, true);
});
