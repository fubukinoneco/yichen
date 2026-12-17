import assert from "node:assert/strict";
import test from "node:test";

import { WindowLifecycleOperationCoordinator } from "../src/windows/window-lifecycle-operation-coordinator.js";

test("window lifecycle operations serialize and keep monotonic generations", async () => {
  const coordinator = new WindowLifecycleOperationCoordinator();
  const order: string[] = [];
  let releaseFirst: (() => void) | undefined;
  const firstGate = new Promise<void>((resolve) => {
    releaseFirst = resolve;
  });

  const first = coordinator.run(async ({ generation }) => {
    order.push(`first:start:${generation}`);
    await firstGate;
    order.push(`first:end:${generation}`);
    return "first";
  });
  const second = coordinator.run(async ({ generation }) => {
    order.push(`second:${generation}`);
    return "second";
  });

  await Promise.resolve();
  assert.deepEqual(coordinator.snapshot(), {
    generation: 2,
    pending: 2,
    running: true,
  });
  assert.deepEqual(order, ["first:start:1"]);
  releaseFirst?.();

  assert.equal(await first, "first");
  assert.equal(await second, "second");
  assert.deepEqual(order, ["first:start:1", "first:end:1", "second:2"]);
  assert.deepEqual(coordinator.snapshot(), {
    generation: 2,
    pending: 0,
    running: false,
  });
});

test("a failed lifecycle operation cannot poison the following operation", async () => {
  const coordinator = new WindowLifecycleOperationCoordinator();
  await assert.rejects(
    coordinator.run(async () => {
      throw new Error("expected failure");
    }),
    /expected failure/,
  );

  assert.equal(await coordinator.run(async ({ generation }) => generation), 2);
  await coordinator.synchronize();
  assert.equal(coordinator.snapshot().pending, 0);
});

test("a queued close remains ahead of later ordinary opens, including through layout commit", async () => {
  const coordinator = new WindowLifecycleOperationCoordinator();
  const order: string[] = [];
  let remoteReady!: () => void;
  let saveCommitted!: () => void;
  let saveStarted!: () => void;
  const remote = new Promise<void>((resolve) => { remoteReady = resolve; });
  const save = new Promise<void>((resolve) => { saveCommitted = resolve; });
  const committing = new Promise<void>((resolve) => { saveStarted = resolve; });
  const open = coordinator.run(async (operation) => {
    await operation.awaitRemotePreparation(remote);
    order.push("save:start");
    saveStarted();
    await save;
    order.push("save:end");
  });
  await Promise.resolve();
  const close = coordinator.run(async () => { order.push("close"); });
  const unrelated = coordinator.runIndependentOpen(() => { order.push("ordinary open"); });
  assert.deepEqual(order, []);
  remoteReady();
  await committing;
  assert.deepEqual(order, ["save:start"]);
  saveCommitted();
  await Promise.all([open, close, unrelated]);
  assert.deepEqual(order, ["save:start", "save:end", "close", "ordinary open"]);
});
