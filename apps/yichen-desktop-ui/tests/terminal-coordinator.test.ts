import assert from "node:assert/strict";
import test from "node:test";

import {
  createTerminalCoordinator,
  type TerminalScheduler,
} from "../src/components/terminal/terminal-coordinator.js";
import type {
  TerminalSourceId,
  TerminalSourceRegistry,
} from "../src/components/terminal/terminal-source-port.js";

test("terminal reads only while subscribed and polls only the selected source", async () => {
  const calls: TerminalSourceId[] = [];
  const sources = sourceRegistry(async (sourceId) => {
    calls.push(sourceId);
    return [`${sourceId}.line`];
  });
  const scheduler = fakeScheduler();
  const coordinator = createTerminalCoordinator(sources, scheduler.port);

  assert.deepEqual(calls, []);
  const unsubscribe = coordinator.subscribe(() => undefined);
  await nextTask();
  assert.deepEqual(calls, ["llm_workbench"]);
  assert.equal(scheduler.pending(), 1);

  scheduler.runNext();
  await nextTask();
  assert.deepEqual(calls, ["llm_workbench", "llm_workbench"]);

  coordinator.selectSource("yichen_architecture");
  await nextTask();
  assert.deepEqual(calls, [
    "llm_workbench",
    "llm_workbench",
    "yichen_architecture",
  ]);
  assert.equal(coordinator.getSnapshot().sourceId, "yichen_architecture");
  assert.deepEqual(coordinator.getSnapshot().lines, [
    "yichen_architecture.line",
  ]);

  const clearedCallback = scheduler.peek();
  unsubscribe();
  assert.equal(scheduler.pending(), 0);
  clearedCallback?.();
  await nextTask();
  assert.equal(calls.length, 3);
  assert.equal(coordinator.getSnapshot().status, "idle");
});

test("terminal source switch aborts and ignores the previous source read", async () => {
  const llm = deferred<ReadonlyArray<string>>();
  const calls: TerminalSourceId[] = [];
  const llmRequest: { signal: AbortSignal | null } = { signal: null };
  const sources = sourceRegistry((sourceId, signal) => {
    calls.push(sourceId);
    if (sourceId === "llm_workbench") {
      llmRequest.signal = signal;
      return llm.promise;
    }
    return Promise.resolve([`${sourceId}.fresh`]);
  });
  const coordinator = createTerminalCoordinator(sources, fakeScheduler().port);
  const unsubscribe = coordinator.subscribe(() => undefined);

  assert.deepEqual(calls, ["llm_workbench"]);
  coordinator.selectSource("beichen_hub");
  assert.equal(llmRequest.signal?.aborted, true);
  assert.deepEqual(calls, ["llm_workbench", "beichen_hub"]);
  await nextTask();
  assert.deepEqual(coordinator.getSnapshot().lines, ["beichen_hub.fresh"]);

  llm.resolve(["llm_workbench.stale"]);
  await nextTask();
  assert.equal(coordinator.getSnapshot().sourceId, "beichen_hub");
  assert.deepEqual(coordinator.getSnapshot().lines, ["beichen_hub.fresh"]);
  unsubscribe();
});

function sourceRegistry(
  read: (
    sourceId: TerminalSourceId,
    signal: AbortSignal,
  ) => Promise<ReadonlyArray<string>>,
): TerminalSourceRegistry {
  return {
    llm_workbench: {
      read: (signal) => read("llm_workbench", signal),
    },
    yichen_architecture: {
      read: (signal) => read("yichen_architecture", signal),
    },
    beichen_hub: {
      read: (signal) => read("beichen_hub", signal),
    },
  };
}

function fakeScheduler() {
  const callbacks = new Map<number, () => void>();
  let nextTimerId = 1;
  const port: TerminalScheduler = {
    now: () => 100,
    setTimeout(callback) {
      const timerId = nextTimerId;
      nextTimerId += 1;
      callbacks.set(timerId, callback);
      return timerId;
    },
    clearTimeout(timerId) {
      callbacks.delete(timerId);
    },
  };
  return {
    port,
    pending: () => callbacks.size,
    peek: () => callbacks.values().next().value,
    runNext() {
      const entry = callbacks.entries().next().value;
      if (entry === undefined) return;
      callbacks.delete(entry[0]);
      entry[1]();
    },
  };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((resolvePromise) => {
    resolve = resolvePromise;
  });
  return { promise, resolve };
}

function nextTask(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}
