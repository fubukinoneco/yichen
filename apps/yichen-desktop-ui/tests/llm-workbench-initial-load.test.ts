import assert from "node:assert/strict";
import test from "node:test";

import {
  type LlmWorkbenchInitialLoadPhase,
  observeLlmWorkbenchInitialLoad,
} from "../src/components/settings/llm-workbench-initial-load.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import type { LlmWorkbenchControlSnapshot } from "../src/platform/llm-workbench-runtime.js";

const snapshot = {} as LlmWorkbenchControlSnapshot;
const notReady = () =>
  new DesktopRuntimeError("llm.workbench.not_ready", "test");
const flush = async () => {
  await Promise.resolve();
  await Promise.resolve();
};

function observer(load: () => Promise<LlmWorkbenchControlSnapshot>) {
  const phases: LlmWorkbenchInitialLoadPhase[] = [];
  const successes: LlmWorkbenchControlSnapshot[] = [];
  const failures: unknown[] = [];
  const stop = observeLlmWorkbenchInitialLoad({
    load,
    phase: (phase) => phases.push(phase),
    ready: (value) => successes.push(value),
    failed: (error) => failures.push(error),
  });
  return { phases, successes, failures, stop };
}

test("initial not_ready retries serially at 1, 2, 4, then 5 seconds and stops on success", async (context) => {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  let calls = 0;
  const state = observer(async () => {
    calls += 1;
    if (calls <= 5) throw notReady();
    return snapshot;
  });
  await flush();
  for (const delay of [1_000, 2_000, 4_000, 5_000, 5_000]) {
    const previous = calls;
    context.mock.timers.tick(delay - 1);
    await flush();
    assert.equal(calls, previous);
    context.mock.timers.tick(1);
    await flush();
    assert.equal(calls, previous + 1);
  }
  assert.deepEqual(state.successes, [snapshot]);
  assert.deepEqual(state.failures, []);
  context.mock.timers.tick(120_000);
  await flush();
  assert.equal(calls, 6);
  assert.equal(state.phases.at(-1), "initializing");
});

test("only explicit not_ready is retried", async (context) => {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  for (const error of [
    new DesktopRuntimeError("llm.workbench.runtime_unavailable", "test"),
    new DesktopRuntimeError("identity.authentication_required", "test"),
    new DesktopRuntimeError("ipc.invalid_response_envelope", "test"),
    new Error("llm.workbench.not_ready"),
  ]) {
    let calls = 0;
    const state = observer(async () => {
      calls += 1;
      throw error;
    });
    await flush();
    context.mock.timers.tick(120_000);
    await flush();
    assert.equal(calls, 1);
    assert.deepEqual(state.failures, [error]);
    assert.deepEqual(state.phases, ["loading"]);
  }
});

test("observation pauses at 60 seconds and a fresh manual attempt can succeed", async (context) => {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  let calls = 0;
  const state = observer(async () => {
    calls += 1;
    throw notReady();
  });
  await flush();
  for (let second = 0; second < 60; second += 1) {
    context.mock.timers.tick(1_000);
    await flush();
  }
  assert.equal(state.phases.at(-1), "paused");
  assert.deepEqual(state.failures, []);
  const before = calls;
  context.mock.timers.tick(120_000);
  await flush();
  assert.equal(calls, before);
  state.stop();
  const retry = observer(async () => snapshot);
  await flush();
  assert.deepEqual(retry.successes, [snapshot]);
});

test("a pending request becomes nonbusy after the budget without a duplicate and accepts late success", async (context) => {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  let resolve!: (value: LlmWorkbenchControlSnapshot) => void;
  let calls = 0;
  const state = observer(() => {
    calls += 1;
    return new Promise((done) => {
      resolve = done;
    });
  });
  context.mock.timers.tick(60_000);
  assert.deepEqual(state.phases, ["loading", "pending"]);
  context.mock.timers.tick(120_000);
  assert.equal(calls, 1);
  resolve(snapshot);
  await flush();
  assert.deepEqual(state.successes, [snapshot]);
});

test("late not_ready pauses, while a late real error stays an error", async (context) => {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  for (const error of [notReady(), new Error("protocol failed")]) {
    let reject!: (error: unknown) => void;
    const state = observer(
      () =>
        new Promise((_, fail) => {
          reject = fail;
        }),
    );
    context.mock.timers.tick(60_000);
    reject(error);
    await flush();
    if (error instanceof DesktopRuntimeError) {
      assert.equal(state.phases.at(-1), "paused");
      assert.deepEqual(state.failures, []);
    } else {
      assert.deepEqual(state.failures, [error]);
    }
    state.stop();
  }
});

test("cleanup cancels scheduled work and ignores obsolete success or failure", async (context) => {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  let calls = 0;
  const scheduled = observer(async () => {
    calls += 1;
    throw notReady();
  });
  await flush();
  scheduled.stop();
  context.mock.timers.tick(120_000);
  await flush();
  assert.equal(calls, 1);
  for (const fail of [false, true]) {
    let settle!: () => void;
    const obsolete = observer(
      () =>
        new Promise((resolve, reject) => {
          settle = () => (fail ? reject(notReady()) : resolve(snapshot));
        }),
    );
    obsolete.stop();
    settle();
    await flush();
    assert.deepEqual(obsolete.successes, []);
    assert.deepEqual(obsolete.failures, []);
    assert.deepEqual(obsolete.phases, ["loading"]);
  }
});
