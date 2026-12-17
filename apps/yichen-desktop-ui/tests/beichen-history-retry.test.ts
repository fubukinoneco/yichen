import assert from "node:assert/strict";
import test from "node:test";

import { retryBeichenHistoryLoad } from "../src/platform/beichen-history-retry.js";
import { stableBeichenErrorCode } from "../src/platform/beichen-runtime.js";
import { normalizeInvokeError } from "../src/platform/ipc-client.js";

test("busy history defers initialization without displaying a failure", async () => {
  let attempts = 0;
  const failures: string[] = [];
  await retryBeichenHistoryLoad({
    isCurrent: () => true,
    load: async () => {
      attempts += 1;
      if (attempts === 1) {
        throw normalizeInvokeError(
          "beichen.conversation_history_busy",
          "history-trace",
        );
      }
    },
    errorCode: stableBeichenErrorCode,
    reportRetry: (code) => failures.push(code),
    pause: async () => {},
  });
  assert.equal(attempts, 2);
  assert.deepEqual(failures, []);
});

test("history load retries with bounded backoff and reports one stable failure", async () => {
  let attempts = 0;
  const failures: string[] = [];
  const pauses: number[] = [];

  await retryBeichenHistoryLoad({
    isCurrent: () => true,
    load: async () => {
      attempts += 1;
      if (attempts < 3) throw new Error("same failure");
    },
    errorCode: () => "beichen.history_store_unavailable",
    reportRetry: (code) => failures.push(code),
    pause: async (delayMs) => {
      pauses.push(delayMs);
    },
  });

  assert.equal(attempts, 3);
  assert.deepEqual(failures, ["beichen.history_store_unavailable"]);
  assert.deepEqual(pauses, [500, 1_000]);
});

test("history retry cancels when the authenticated identity scope changes", async () => {
  let current = true;
  let attempts = 0;
  const failures: string[] = [];

  await retryBeichenHistoryLoad({
    isCurrent: () => current,
    load: async () => {
      attempts += 1;
      throw new Error("scope changed");
    },
    errorCode: () => "beichen.history_store_unavailable",
    reportRetry: (code) => failures.push(code),
    pause: async () => {
      current = false;
    },
  });

  assert.equal(attempts, 1);
  assert.deepEqual(failures, ["beichen.history_store_unavailable"]);
});

test("a sustained busy history reports once without ending the initial load", async () => {
  const pauses: number[] = [];
  const notifications: string[] = [];
  const busy = "beichen.conversation_history_busy";
  await retryBeichenHistoryLoad({
    isCurrent: () => true,
    load: async () => {
      if (pauses.length < 6) throw new Error(busy);
    },
    errorCode: () => busy,
    reportRetry: (code) => {
      assert.equal(pauses.length, 4);
      notifications.push(code);
    },
    pause: async (delayMs) => { pauses.push(delayMs); },
  });
  assert.deepEqual(pauses, [500, 1000, 2000, 4000, 5000, 5000]);
  assert.deepEqual(notifications, [busy]);
});
