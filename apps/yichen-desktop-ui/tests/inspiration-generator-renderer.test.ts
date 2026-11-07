import assert from "node:assert/strict";
import test from "node:test";

import { createInitializationSingleflight } from "../../../components/system/yichen.inspiration_generator/frontend/inspiration-generator-renderer.js";

test("initialization shares concurrent work, releases a rejected attempt, and retains success", async () => {
  let calls = 0;
  const firstFailure = new Error("first initialization failed");
  let resolveRetry!: () => void;
  const retry = new Promise<void>((resolve) => {
    resolveRetry = resolve;
  });
  const initialize = createInitializationSingleflight(() => {
    calls += 1;
    if (calls === 1) return Promise.reject(firstFailure);
    return retry;
  });

  const firstAttempt = initialize();
  assert.strictEqual(initialize(), firstAttempt);
  await assert.rejects(firstAttempt, /first initialization failed/u);

  const retryAttempt = initialize();
  assert.strictEqual(initialize(), retryAttempt);
  assert.equal(calls, 2);
  assert.notStrictEqual(retryAttempt, firstAttempt);

  resolveRetry();
  await retryAttempt;
  assert.strictEqual(initialize(), retryAttempt);
  assert.equal(calls, 2);
});
