import assert from "node:assert/strict";
import test from "node:test";

import {
  ComponentProjectionHandoffError,
  componentProjectionHandoffMetrics,
  registerComponentProjectionHandoff,
  runComponentProjectionTransition,
  synchronizeComponentProjectionHandoff,
} from "../src/components/component-projection-handoff.js";
import {
  installYichenDiagnosticsTestBridge,
  type YichenDiagnosticRecord,
} from "../src/diagnostics/yichen-diagnostics.js";
import {
  captureNotificationHistory,
  clearNotificationHistory,
} from "../src/notifications/notification-center.js";

test("projection handoff is scoped and stale unregister cannot remove a replacement", async () => {
  const calls: string[] = [];
  const unregisterOld = registerComponentProjectionHandoff(
    "yichen.test",
    "instance-token-safe",
    () => {
      calls.push("old");
    },
  );
  const unregisterCurrent = registerComponentProjectionHandoff(
    "yichen.test",
    "instance-token-safe",
    () => {
      calls.push("current");
    },
  );

  unregisterOld();
  await synchronizeComponentProjectionHandoff(
    "yichen.test",
    "instance-token-safe",
  );
  assert.deepEqual(calls, ["current"]);

  unregisterCurrent();
  await synchronizeComponentProjectionHandoff(
    "yichen.test",
    "instance-token-safe",
  );
  assert.deepEqual(calls, ["current"]);
});

test("concurrent projection transitions coalesce one flush", async () => {
  let release: (() => void) | undefined;
  const blocked = new Promise<void>((resolve) => {
    release = resolve;
  });
  let calls = 0;
  const unregister = registerComponentProjectionHandoff(
    "yichen.test",
    "instance-coalesced",
    async () => {
      calls += 1;
      await blocked;
    },
  );

  const first = synchronizeComponentProjectionHandoff(
    "yichen.test",
    "instance-coalesced",
  );
  const second = synchronizeComponentProjectionHandoff(
    "yichen.test",
    "instance-coalesced",
  );
  await Promise.resolve();
  assert.equal(calls, 1);
  release?.();
  await Promise.all([first, second]);
  assert.equal(calls, 1);
  unregister();
});

test("timeout quarantines one token without reentry and a replacement recovers", async () => {
  clearNotificationHistory();
  const writes: unknown[] = [];
  const restore = installYichenDiagnosticsTestBridge(async (request) => {
    writes.push(request);
    return {
      contract_version: 1,
      sequence: writes.length,
      recorded_at_unix_ms: 1,
      code: request.code,
      severity: "error",
      subsystem: "component_runtime",
      operation: "handoff",
      phase: "runtime",
      result: "failed",
      retryable: true,
      correlation_id: request.correlation_id,
      trace_id: request.trace_id,
      component_id: request.component_id,
      instance_id: request.instance_id,
      cause_code: request.cause_code,
    } satisfies YichenDiagnosticRecord;
  });
  const blocked = new Promise<void>(() => undefined);
  let calls = 0;
  const unregisterOld = registerComponentProjectionHandoff(
    "yichen.test",
    "instance-timeout",
    async () => {
      calls += 1;
      await blocked;
    },
  );

  try {
    await assert.rejects(
      synchronizeComponentProjectionHandoff(
        "yichen.test",
        "instance-timeout",
        5,
      ),
      (error: unknown) =>
        error instanceof ComponentProjectionHandoffError &&
        error.code === "timeout",
    );
    await Promise.resolve();
    assert.deepEqual(componentProjectionHandoffMetrics(), {
      operations: 1,
      quarantinedOperations: 1,
      registrations: 1,
    });

    await assert.rejects(
      synchronizeComponentProjectionHandoff(
        "yichen.test",
        "instance-timeout",
        100,
      ),
      (error: unknown) =>
        error instanceof ComponentProjectionHandoffError &&
        error.code === "timeout",
    );
    assert.equal(calls, 1, "a quarantined token must not re-enter its handler");
    assert.equal(writes.length, 1, "one failed operation owns one diagnostic");

    const unregisterCurrent = registerComponentProjectionHandoff(
      "yichen.test",
      "instance-timeout",
      () => {
        calls += 1;
      },
    );
    unregisterOld();
    await synchronizeComponentProjectionHandoff(
      "yichen.test",
      "instance-timeout",
      100,
    );
    assert.equal(calls, 2);
    assert.equal(writes.length, 1);
    assert.equal(captureNotificationHistory().length, 1);
    assert.equal(componentProjectionHandoffMetrics().operations, 0);
    unregisterCurrent();
  } finally {
    unregisterOld();
    restore();
    clearNotificationHistory();
  }
});

test("handler failure is typed and prevents a successful handoff", async () => {
  const unregister = registerComponentProjectionHandoff(
    "yichen.test",
    "instance-failure",
    () => {
      throw new Error("publish failed");
    },
  );
  await assert.rejects(
    synchronizeComponentProjectionHandoff("yichen.test", "instance-failure"),
    (error: unknown) =>
      error instanceof ComponentProjectionHandoffError &&
      error.code === "handler_failed" &&
      error.cause instanceof Error,
  );
  unregister();
});

test("host transition starts only after the registered handoff completes", async () => {
  const order: string[] = [];
  const unregister = registerComponentProjectionHandoff(
    "yichen.test",
    "instance-transition-order",
    async () => {
      order.push("handoff:start");
      await Promise.resolve();
      order.push("handoff:end");
    },
  );
  const result = await runComponentProjectionTransition(
    "yichen.test",
    "instance-transition-order",
    async () => {
      order.push("backend:activate");
      return "binding";
    },
  );
  assert.equal(result, "binding");
  assert.deepEqual(order, ["handoff:start", "handoff:end", "backend:activate"]);
  unregister();
});

test("projection close freezes while retaining instance resources", async () => {
  const contexts: Array<
    Readonly<{
      executionDisposition: string;
      resourceDisposition: string;
      reason: string;
    }>
  > = [];
  const unregister = registerComponentProjectionHandoff(
    "yichen.test",
    "instance-disposition",
    (context) => {
      contexts.push(context);
    },
  );

  await runComponentProjectionTransition(
    "yichen.test",
    "instance-disposition",
    () => undefined,
    { preserveInstanceResources: true, reason: "full_page_open" },
  );
  await runComponentProjectionTransition(
    "yichen.test",
    "instance-disposition",
    () => undefined,
    { reason: "projection_close" },
  );

  assert.deepEqual(contexts, [
    {
      executionDisposition: "continue",
      resourceDisposition: "transfer",
      reason: "full_page_open",
    },
    {
      executionDisposition: "suspend",
      resourceDisposition: "retain_instance",
      reason: "projection_close",
    },
  ]);
  unregister();
});

test("legacy desktop preservation normalizes to pause and instance retention", async () => {
  const contexts: unknown[] = [];
  const unregister = registerComponentProjectionHandoff(
    "yichen.test",
    "instance-desktop-sleep",
    (context) => {
      contexts.push(context);
    },
  );

  await runComponentProjectionTransition(
    "yichen.test",
    "instance-desktop-sleep",
    () => undefined,
    { preserveInstanceResources: true, reason: "desktop_switch" },
  );

  assert.deepEqual(contexts, [
    {
      executionDisposition: "pause",
      resourceDisposition: "retain_instance",
      reason: "desktop_switch",
    },
  ]);
  unregister();
});

test("a concurrent final release is serialized after a preserving flush", async () => {
  let releaseFirst: (() => void) | undefined;
  const blocked = new Promise<void>((resolve) => {
    releaseFirst = resolve;
  });
  let releaseSecond: (() => void) | undefined;
  const releaseBlocked = new Promise<void>((resolve) => {
    releaseSecond = resolve;
  });
  let signalReleaseStarted: (() => void) | undefined;
  const releaseStarted = new Promise<void>((resolve) => {
    signalReleaseStarted = resolve;
  });
  const calls: string[] = [];
  const unregister = registerComponentProjectionHandoff(
    "yichen.test",
    "instance-escalated-release",
    async (context) => {
      calls.push(context.resourceDisposition);
      if (context.resourceDisposition === "transfer") await blocked;
      else {
        signalReleaseStarted?.();
        await releaseBlocked;
      }
    },
  );
  const preserving = synchronizeComponentProjectionHandoff(
    "yichen.test",
    "instance-escalated-release",
    100,
    { resourceDisposition: "preserve", reason: "refresh" },
  );
  await Promise.resolve();
  const releasing = synchronizeComponentProjectionHandoff(
    "yichen.test",
    "instance-escalated-release",
    100,
    { resourceDisposition: "release", reason: "projection_close" },
  );
  assert.deepEqual(calls, ["transfer"]);
  let preservingResolved = false;
  void preserving.then(() => {
    preservingResolved = true;
  });
  releaseFirst?.();
  await releaseStarted;
  assert.deepEqual(calls, ["transfer", "release"]);
  assert.equal(preservingResolved, false);
  releaseSecond?.();
  await Promise.all([preserving, releasing]);
  assert.deepEqual(calls, ["transfer", "release"]);
  assert.equal(preservingResolved, true);
  unregister();
});
