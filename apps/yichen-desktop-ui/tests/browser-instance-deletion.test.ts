import assert from "node:assert/strict";
import test from "node:test";

import type {
  BrowserInstanceSnapshot,
  BrowserRuntimeSnapshot,
} from "../../../.tmp/yichen-contracts/index.js";
import {
  BrowserInstanceDeletionError,
  type BrowserInstanceDeletionPort,
  deleteBrowserInstance,
} from "../src/components/browser/browser-instance-deletion.js";

const instance: BrowserInstanceSnapshot = {
  browser_instance_id: "browser-0000000000000001",
  title: "测试浏览器",
  current_url: "https://example.com/current",
  last_successful_url: "https://example.com/saved",
  navigation_state: "ready",
  execution_state: "running",
  created_at_unix_ms: 1n,
  last_used_at_unix_ms: 2n,
};

function snapshot(
  instances: ReadonlyArray<BrowserInstanceSnapshot>,
): BrowserRuntimeSnapshot {
  return {
    schema_version: 1,
    scope: "local_personal",
    instances: [...instances],
    blocked_popups: [],
  };
}

test("browser deletion prunes persisted projections before closing and committing runtime state", async () => {
  const calls: string[] = [];
  const runtime: BrowserInstanceDeletionPort = {
    async close(browserInstanceId) {
      calls.push(`close:${browserInstanceId}`);
      return snapshot([]);
    },
  };

  const result = await deleteBrowserInstance(
    instance,
    runtime,
    async (instanceId) => {
      calls.push(`persist:${instanceId}`);
      return 7;
    },
    (instanceId, revision) => calls.push(`commit:${instanceId}:${revision}`),
  );

  assert.equal(result.snapshot.instances.length, 0);
  assert.equal(result.layoutRevision, 7);
  assert.equal(result.appearanceCleanupFailed, false);
  assert.deepEqual(calls, [
    "persist:browser-0000000000000001",
    "commit:browser-0000000000000001:7",
    "close:browser-0000000000000001",
  ]);
});

test("browser appearance cleanup runs only after runtime destruction and cannot roll it back", async () => {
  const calls: string[] = [];
  const result = await deleteBrowserInstance(
    instance,
    {
      async close(browserInstanceId) {
        calls.push(`close:${browserInstanceId}`);
        return snapshot([]);
      },
    },
    async () => 9,
    () => undefined,
    async (browserInstanceId) => {
      calls.push(`cleanup:${browserInstanceId}`);
      throw new Error("indexed db blocked");
    },
  );

  assert.equal(result.appearanceCleanupFailed, true);
  assert.deepEqual(calls, [
    "close:browser-0000000000000001",
    "cleanup:browser-0000000000000001",
  ]);
});

test("projection persistence failure leaves the logical and native browser instance intact", async () => {
  let runtimeClosed = false;
  let committed = false;
  await assert.rejects(
    () =>
      deleteBrowserInstance(
        instance,
        {
          async close() {
            runtimeClosed = true;
            return snapshot([]);
          },
        },
        async () => {
          throw new Error("layout write failed");
        },
        () => {
          committed = true;
        },
      ),
    (error) =>
      error instanceof BrowserInstanceDeletionError &&
      error.code === "projection_persistence_failed",
  );

  assert.equal(runtimeClosed, false);
  assert.equal(committed, false);
});

test("runtime close failure keeps frontend projections aligned with persisted removal", async () => {
  let committed = false;
  let appearanceCleaned = false;
  await assert.rejects(
    () =>
      deleteBrowserInstance(
        instance,
        {
          async close() {
            throw new Error("native close failed");
          },
        },
        async () => 8,
        () => {
          committed = true;
        },
        async () => {
          appearanceCleaned = true;
        },
      ),
    (error) =>
      error instanceof BrowserInstanceDeletionError &&
      error.code === "runtime_close_failed",
  );

  assert.equal(committed, true);
  assert.equal(appearanceCleaned, false);
});

test("controlled termination uses the native service management port, never ordinary close", async () => {
  const calls: string[] = [];
  const controlled = { ...instance, browser_instance_id: "beichen-browser-0000000000000001", beichen_controlled: true };
  await deleteBrowserInstance(controlled, {
    async close() { throw new Error("ordinary close must not run"); },
    async endControlledInstance(id) { calls.push(`end:${id}`); return snapshot([]); },
  }, async (id) => { calls.push(`persist:${id}`); return 10; },
  (id) => calls.push(`commit:${id}`));
  assert.deepEqual(calls, [`persist:${controlled.browser_instance_id}`, `commit:${controlled.browser_instance_id}`, `end:${controlled.browser_instance_id}`]);
});

test("controlled termination never falls back to ordinary close when management is unavailable", async () => {
  let ordinaryClosed = false;
  await assert.rejects(() => deleteBrowserInstance({ ...instance, beichen_controlled: true }, {
    async close() { ordinaryClosed = true; return snapshot([]); },
  }, async () => 11, () => undefined),
  (error) => error instanceof BrowserInstanceDeletionError && error.code === "runtime_close_failed");
  assert.equal(ordinaryClosed, false);
});
