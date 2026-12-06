import assert from "node:assert/strict";
import test from "node:test";
import { preparePersonalModuleExit, settlePersonalModuleWrites } from "../src/platform/personal-module-lifecycle.js";
import { exitPreparationErrorText } from "../src/core/exit-view.js";
import { registerComponentProjectionHandoff, synchronizeAllComponentProjectionHandoffs } from "../src/components/component-projection-handoff.js";

test("exit waits for every module owner even when an earlier save fails", async () => {
  let finish!: () => void;
  let returned = false;
  const pending = settlePersonalModuleWrites([
    async () => { throw new Error("storage failed"); },
    () => new Promise<void>(resolve => { finish = resolve; }),
  ]).finally(() => { returned = true; });
  await Promise.resolve(); await Promise.resolve();
  assert.equal(returned, false);
  finish();
  await assert.rejects(pending, /personal_modules_unsettled/u);
});

test("unsaved originals block exit without invoking an implicit save", async () => {
  await assert.rejects(settlePersonalModuleWrites([async () => { throw new Error("notebook.unsaved_original_source"); }, async () => undefined]),
    /notebook.unsaved_original_source/u);
  assert.match(exitPreparationErrorText(new Error("notebook.unsaved_original_source")), /未被自动改写/u);
  await settlePersonalModuleWrites([async () => undefined]);
});

test("global exit handoff retains component jobs and waits for the other owner after a failure", async () => {
  const seen: string[] = [];
  let finish!: () => void;
  const removeA = registerComponentProjectionHandoff("fixture.a", "instance-a", async context => {
    assert.deepEqual(context, { executionDisposition: "continue", resourceDisposition: "retain_instance", reason: "app_exit" });
    seen.push("a"); throw new Error("save rejected");
  });
  const removeB = registerComponentProjectionHandoff("fixture.b", "instance-b", () => new Promise<void>(resolve => {
    seen.push("b"); finish = resolve;
  }));
  try {
    let returned = false;
    const pending = synchronizeAllComponentProjectionHandoffs("app_exit").finally(() => { returned = true; });
    await new Promise(resolve => setTimeout(resolve, 0));
    assert.deepEqual(seen, ["a", "b"]); assert.equal(returned, false);
    finish();
    await assert.rejects(pending, /handler_failed/u);
  } finally { removeA(); removeB(); }
});

test("real exit acquires a non-destructive hold before flushing and retains it for native confirmation", async () => {
  const calls: string[] = [];
  const hold = { release() { calls.push("release"); } };
  const prepared = await preparePersonalModuleExit("identity_logout", {
    hold: async () => { calls.push("hold"); return hold; },
    flush: async reason => { assert.ok(reason); calls.push(reason); },
  });
  assert.equal(prepared, hold);
  assert.deepEqual(calls, ["hold", "identity_logout"]);
  prepared.release();
  assert.deepEqual(calls, ["hold", "identity_logout", "release"]);
});

test("failed save releases the exit hold instead of destroying or replacing an instance", async () => {
  let released = 0;
  await assert.rejects(preparePersonalModuleExit("app_exit", {
    hold: async () => ({ release() { released += 1; } }),
    flush: async () => { throw new Error("notebook.unsaved_original_source"); },
  }), /notebook.unsaved_original_source/u);
  assert.equal(released, 1);
  assert.match(exitPreparationErrorText(new Error("multimedia.exit_hold_timeout")), /保留播放现场/u);
});
