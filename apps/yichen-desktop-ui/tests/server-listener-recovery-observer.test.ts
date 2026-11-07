import assert from "node:assert/strict";
import test from "node:test";

import { observeServerListenerRecovery } from "../src/components/server/server-listener-recovery-observer.js";
import type { ServerControlSnapshot } from "../src/platform/server-control-runtime.js";

const pendingSnapshot = {
  initialized: true,
  server_supported: true,
  listener: {
    desired_enabled: true,
    enabled: false,
    state: "stopped",
    recovery_state: "pending",
    listen_addresses: [],
  },
} as unknown as ServerControlSnapshot;

const succeededSnapshot = {
  ...pendingSnapshot,
  listener: {
    ...pendingSnapshot.listener,
    enabled: true,
    state: "listening",
    recovery_state: "succeeded",
  },
} as ServerControlSnapshot;

async function flushMicrotasks(): Promise<void> {
  await Promise.resolve();
  await Promise.resolve();
  await Promise.resolve();
}

function deferred<T>(): Readonly<{
  promise: Promise<T>;
  resolve: (value: T) => void;
}> {
  let resolvePromise: (value: T) => void = () => {
    throw new Error("deferred resolver was not installed");
  };
  const promise = new Promise<T>((resolve) => {
    resolvePromise = resolve;
  });
  return { promise, resolve: resolvePromise };
}

function callRequiredListener(listener: (() => void) | null): void {
  assert.ok(listener !== null);
  listener();
}

test("listener recovery subscribes before its single initial snapshot", async () => {
  const order: Array<string> = [];
  let stopped = false;
  const observed: Array<ServerControlSnapshot> = [];
  const stop = observeServerListenerRecovery(
    {
      async subscribeListenerRecoveryChanged() {
        order.push("subscribe");
        return () => {
          stopped = true;
        };
      },
      async snapshot() {
        order.push("snapshot");
        return pendingSnapshot;
      },
    },
    {
      onSnapshot(snapshot) {
        observed.push(snapshot);
      },
      onSnapshotError(cause) {
        assert.fail(String(cause));
      },
      onSubscriptionError(cause) {
        assert.fail(String(cause));
      },
    },
  );

  await flushMicrotasks();
  assert.deepEqual(order, ["subscribe", "snapshot"]);
  assert.deepEqual(observed, [pendingSnapshot]);
  stop();
  assert.equal(stopped, true);
});

test("pending recovery stays passive without a notification instead of polling for 90 seconds", async (context) => {
  context.mock.timers.enable({ apis: ["setInterval", "setTimeout"] });
  let snapshotCalls = 0;
  observeServerListenerRecovery(
    {
      async subscribeListenerRecoveryChanged() {
        return () => undefined;
      },
      async snapshot() {
        snapshotCalls += 1;
        return pendingSnapshot;
      },
    },
    {
      onSnapshot() {},
      onSnapshotError(cause) {
        assert.fail(String(cause));
      },
      onSubscriptionError(cause) {
        assert.fail(String(cause));
      },
    },
  );

  await flushMicrotasks();
  assert.equal(snapshotCalls, 1);
  context.mock.timers.tick(90_000);
  await flushMicrotasks();
  assert.equal(snapshotCalls, 1);
});

test("a terminal recovery notification requests exactly one fresh snapshot", async () => {
  let notifyRecoveryChanged: (() => void) | null = null;
  let snapshotCalls = 0;
  const observed: Array<ServerControlSnapshot> = [];
  observeServerListenerRecovery(
    {
      async subscribeListenerRecoveryChanged(listener) {
        notifyRecoveryChanged = listener;
        return () => undefined;
      },
      async snapshot() {
        snapshotCalls += 1;
        return snapshotCalls === 1 ? pendingSnapshot : succeededSnapshot;
      },
    },
    {
      onSnapshot(snapshot) {
        observed.push(snapshot);
      },
      onSnapshotError(cause) {
        assert.fail(String(cause));
      },
      onSubscriptionError(cause) {
        assert.fail(String(cause));
      },
    },
  );

  await flushMicrotasks();
  assert.ok(notifyRecoveryChanged !== null);
  callRequiredListener(notifyRecoveryChanged);
  await flushMicrotasks();
  assert.equal(snapshotCalls, 2);
  assert.deepEqual(observed, [pendingSnapshot, succeededSnapshot]);
});

test("notifications received during a snapshot coalesce into one follow-up read", async () => {
  let notifyRecoveryChanged: (() => void) | null = null;
  let snapshotCalls = 0;
  const firstEventRead = deferred<ServerControlSnapshot>();
  const coalescedRead = deferred<ServerControlSnapshot>();
  observeServerListenerRecovery(
    {
      async subscribeListenerRecoveryChanged(listener) {
        notifyRecoveryChanged = listener;
        return () => undefined;
      },
      snapshot() {
        snapshotCalls += 1;
        if (snapshotCalls === 1) return Promise.resolve(pendingSnapshot);
        if (snapshotCalls === 2) return firstEventRead.promise;
        return coalescedRead.promise;
      },
    },
    {
      onSnapshot() {},
      onSnapshotError(cause) {
        assert.fail(String(cause));
      },
      onSubscriptionError(cause) {
        assert.fail(String(cause));
      },
    },
  );

  await flushMicrotasks();
  assert.ok(notifyRecoveryChanged !== null);
  callRequiredListener(notifyRecoveryChanged);
  callRequiredListener(notifyRecoveryChanged);
  callRequiredListener(notifyRecoveryChanged);
  callRequiredListener(notifyRecoveryChanged);
  assert.equal(snapshotCalls, 2);

  firstEventRead.resolve(succeededSnapshot);
  await flushMicrotasks();
  assert.equal(snapshotCalls, 3);
  coalescedRead.resolve(succeededSnapshot);
  await flushMicrotasks();
  assert.equal(snapshotCalls, 3);
});

test("subscription failure still performs the initial read without a polling fallback", async () => {
  let subscriptionErrors = 0;
  let snapshotCalls = 0;
  observeServerListenerRecovery(
    {
      async subscribeListenerRecoveryChanged() {
        throw new Error("event channel unavailable");
      },
      async snapshot() {
        snapshotCalls += 1;
        return pendingSnapshot;
      },
    },
    {
      onSnapshot() {},
      onSnapshotError(cause) {
        assert.fail(String(cause));
      },
      onSubscriptionError() {
        subscriptionErrors += 1;
      },
    },
  );

  await flushMicrotasks();
  assert.equal(subscriptionErrors, 1);
  assert.equal(snapshotCalls, 1);
  await flushMicrotasks();
  assert.equal(snapshotCalls, 1);
});
