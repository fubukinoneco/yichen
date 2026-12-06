import assert from "node:assert/strict";
import test from "node:test";

import {
  acquireComponentInstanceResource,
  acquireComponentInstanceService,
  COMPONENT_INSTANCE_RESOURCE_DISPOSE_TIMEOUT_MS,
  COMPONENT_INSTANCE_RESOURCE_MAX_GLOBAL,
  COMPONENT_INSTANCE_RESOURCE_MAX_HOLDERS,
  COMPONENT_INSTANCE_RESOURCE_MAX_PER_INSTANCE,
  ComponentInstanceResourceError,
  componentInstanceResourceCount,
  componentInstanceResourceMetrics,
  componentInstanceResourceRetentionCount,
  disposeAllComponentInstanceResources,
  disposeComponentInstanceResources,
  isComponentInstanceResourceCapacityError,
  releaseComponentInstanceResourceRetention,
  retainComponentInstanceResources,
  retainComponentInstanceResourcesForHandoff,
} from "../src/components/component-instance-resource-owner.js";
import { runComponentProjectionTransition } from "../src/components/component-projection-handoff.js";
import {
  installYichenDiagnosticsTestBridge,
  type YichenDiagnosticRecord,
} from "../src/diagnostics/yichen-diagnostics.js";
import {
  captureNotificationHistory,
  clearNotificationHistory,
} from "../src/notifications/notification-center.js";

test("instance resources are shared by projections and disposed after the last release", async () => {
  const disposed: string[] = [];
  const first = acquireComponentInstanceResource(
    "yichen.test",
    "instance-shared",
    "test.media",
    () => ({
      value: { id: "owned-media" },
      dispose: () => {
        disposed.push("owned-media");
      },
    }),
  );
  const second = acquireComponentInstanceResource(
    "yichen.test",
    "instance-shared",
    "test.media",
    () => {
      throw new Error("the existing resource must be reused");
    },
  );

  assert.equal(first.value, second.value);
  first.release();
  assert.deepEqual(disposed, []);
  second.release();
  await Promise.resolve();
  assert.deepEqual(disposed, ["owned-media"]);
  assert.equal(
    componentInstanceResourceCount("yichen.test", "instance-shared"),
    0,
  );
});

test("projection handoff retains and transfers a resource without a second owner", async () => {
  let disposeCalls = 0;
  const first = acquireComponentInstanceResource(
    "yichen.test",
    "instance-handoff",
    "test.media",
    () => ({
      value: { position: 12 },
      dispose: () => {
        disposeCalls += 1;
      },
    }),
  );
  retainComponentInstanceResourcesForHandoff(
    "yichen.test",
    "instance-handoff",
    100,
  );
  first.release();
  await Promise.resolve();
  assert.equal(disposeCalls, 0);

  const replacement = acquireComponentInstanceResource(
    "yichen.test",
    "instance-handoff",
    "test.media",
    () => {
      throw new Error("handoff must reuse the retained owner");
    },
  );
  assert.equal(replacement.value, first.value);
  assert.equal(componentInstanceResourceCount(), 1);
  replacement.release();
  await Promise.resolve();
  assert.equal(disposeCalls, 1);
});

test("a dormant instance pin retains resources without the handoff timeout", async () => {
  let disposeCalls = 0;
  const first = acquireComponentInstanceResource(
    "yichen.test",
    "instance-dormant",
    "test.media",
    () => ({
      value: { position: 42 },
      dispose: () => {
        disposeCalls += 1;
      },
    }),
  );
  retainComponentInstanceResources("yichen.test", "instance-dormant");
  first.release();
  await new Promise((resolve) => globalThis.setTimeout(resolve, 20));
  assert.equal(disposeCalls, 0);
  assert.equal(componentInstanceResourceRetentionCount(), 1);

  const resumed = acquireComponentInstanceResource(
    "yichen.test",
    "instance-dormant",
    "test.media",
    () => {
      throw new Error("a dormant instance must reuse its retained resource");
    },
  );
  assert.equal(resumed.value, first.value);
  assert.equal(componentInstanceResourceRetentionCount(), 0);
  resumed.release();
  assert.equal(disposeCalls, 1);
});

test("release clears a dormant pin and disposes an unowned instance", () => {
  let disposeCalls = 0;
  const lease = acquireComponentInstanceResource(
    "yichen.test",
    "instance-release-pin",
    "test.media",
    () => ({
      value: "media",
      dispose: () => {
        disposeCalls += 1;
      },
    }),
  );
  retainComponentInstanceResources("yichen.test", "instance-release-pin");
  lease.release();
  assert.equal(disposeCalls, 0);

  releaseComponentInstanceResourceRetention(
    "yichen.test",
    "instance-release-pin",
  );
  assert.equal(disposeCalls, 1);
  assert.equal(componentInstanceResourceRetentionCount(), 0);
});

test("instance service replacement cancels stale deferred cleanup", async () => {
  let disposeCalls = 0;
  const first = acquireComponentInstanceService(
    "yichen.test",
    "instance-service",
    "test.controller",
    () => ({
      value: { generation: 1 },
      dispose: () => {
        disposeCalls += 1;
      },
    }),
  );
  first.release();
  const replacement = acquireComponentInstanceService(
    "yichen.test",
    "instance-service",
    "test.controller",
    () => {
      throw new Error("replacement must adopt the existing service");
    },
  );
  await Promise.resolve();
  assert.equal(replacement.value, first.value);
  assert.equal(disposeCalls, 0);

  first.release();
  replacement.release();
  await Promise.resolve();
  assert.equal(disposeCalls, 1);
});

test("host transition opts into resource preservation explicitly", async () => {
  let disposeCalls = 0;
  const first = acquireComponentInstanceResource(
    "yichen.test",
    "instance-host-transition",
    "test.media",
    () => ({
      value: { id: "continuous" },
      dispose: () => {
        disposeCalls += 1;
      },
    }),
  );
  await runComponentProjectionTransition(
    "yichen.test",
    "instance-host-transition",
    () => undefined,
    { preserveInstanceResources: true },
  );
  first.release();
  assert.equal(disposeCalls, 0);
  const replacement = acquireComponentInstanceResource(
    "yichen.test",
    "instance-host-transition",
    "test.media",
    () => {
      throw new Error("the host-preserved owner must be reused");
    },
  );
  assert.equal(replacement.value, first.value);
  replacement.release();
  assert.equal(disposeCalls, 1);
});

test("an abandoned projection handoff releases its resource after a bound", async () => {
  let disposeCalls = 0;
  const lease = acquireComponentInstanceResource(
    "yichen.test",
    "instance-abandoned",
    "test.media",
    () => ({
      value: "media",
      dispose: () => {
        disposeCalls += 1;
      },
    }),
  );
  retainComponentInstanceResourcesForHandoff(
    "yichen.test",
    "instance-abandoned",
    5,
  );
  lease.release();
  await new Promise((resolve) => globalThis.setTimeout(resolve, 20));
  assert.equal(disposeCalls, 1);
  assert.equal(componentInstanceResourceCount(), 0);
});

test("instance destruction force-disposes retained resources exactly once", async () => {
  let disposeCalls = 0;
  const lease = acquireComponentInstanceResource(
    "yichen.test",
    "instance-destroyed",
    "test.media",
    () => ({
      value: "resource",
      dispose: () => {
        disposeCalls += 1;
      },
    }),
  );
  retainComponentInstanceResourcesForHandoff(
    "yichen.test",
    "instance-destroyed",
  );

  disposeComponentInstanceResources("instance-destroyed");
  disposeComponentInstanceResources("instance-destroyed");
  lease.release();
  await Promise.resolve();
  assert.equal(disposeCalls, 1);
  assert.equal(componentInstanceResourceCount(), 0);
});

test("identity or app teardown cannot leak an owner into the next person", () => {
  const stopped: string[] = [];
  const firstPerson = acquireComponentInstanceResource(
    "yichen.test",
    "instance-person-a",
    "test.media",
    () => ({
      value: "person-a-media",
      dispose: () => {
        stopped.push("person-a-media");
      },
    }),
  );

  disposeAllComponentInstanceResources();
  assert.deepEqual(stopped, ["person-a-media"]);
  assert.equal(componentInstanceResourceCount(), 0);

  const nextPerson = acquireComponentInstanceResource(
    "yichen.test",
    "instance-person-a",
    "test.media",
    () => ({ value: "person-b-media", dispose: () => undefined }),
  );
  assert.notEqual(nextPerson.value, firstPerson.value);
  firstPerson.release();
  nextPerson.release();
  disposeAllComponentInstanceResources();
});

test("per-instance capacity rejects resource-id accumulation and recovers after release", () => {
  disposeAllComponentInstanceResources();
  const diagnostics = captureResourceDiagnostics();
  try {
    const leases = Array.from(
      { length: COMPONENT_INSTANCE_RESOURCE_MAX_PER_INSTANCE },
      (_, index) =>
        acquireComponentInstanceResource(
          "yichen.capacity",
          "instance-capacity",
          `test.capacity_${index}`,
          () => ({ value: index, dispose: () => undefined }),
        ),
    );
    let factoryCalls = 0;
    assert.throws(
      () =>
        acquireComponentInstanceResource(
          "yichen.capacity",
          "instance-capacity",
          "test.capacity_overflow",
          () => {
            factoryCalls += 1;
            return { value: "overflow", dispose: () => undefined };
          },
        ),
      (error) => {
        assert.ok(error instanceof ComponentInstanceResourceError);
        assert.equal(error.code, "instance_capacity_exceeded");
        return true;
      },
    );
    assert.equal(factoryCalls, 0);

    leases.pop()?.release();
    const replacement = acquireComponentInstanceResource(
      "yichen.capacity",
      "instance-capacity",
      "test.capacity_reused",
      () => ({ value: "reused", dispose: () => undefined }),
    );
    assert.equal(replacement.value, "reused");
    for (const lease of leases) lease.release();
    replacement.release();
    assert.deepEqual(componentInstanceResourceMetrics(), {
      activeEntries: 0,
      disposeTimers: 0,
      disposingEntries: 0,
      entries: 0,
      failedDisposals: 0,
      handoffTimers: 0,
      holders: 0,
      pendingCreations: 0,
      retainedEntries: 0,
      timedOutDisposals: 0,
    });
    assert.equal(diagnostics.writes.length, 1);
    assert.equal(
      diagnostics.writes[0]?.cause_code,
      "component.resource_instance_capacity_reached",
    );
  } finally {
    diagnostics.restore();
    disposeAllComponentInstanceResources();
  }
});

test("global capacity bounds owners across instances", () => {
  disposeAllComponentInstanceResources();
  const diagnostics = captureResourceDiagnostics();
  try {
    const leases = Array.from(
      { length: COMPONENT_INSTANCE_RESOURCE_MAX_GLOBAL },
      (_, index) =>
        acquireComponentInstanceResource(
          "yichen.global_capacity",
          `instance-global-${index}`,
          "test.global_resource",
          () => ({ value: index, dispose: () => undefined }),
        ),
    );
    assert.throws(
      () =>
        acquireComponentInstanceResource(
          "yichen.global_capacity",
          "instance-global-overflow",
          "test.global_resource",
          () => ({ value: "overflow", dispose: () => undefined }),
        ),
      (error) => {
        assert.ok(error instanceof ComponentInstanceResourceError);
        assert.equal(error.code, "global_capacity_exceeded");
        return true;
      },
    );
    assert.equal(
      componentInstanceResourceCount(),
      COMPONENT_INSTANCE_RESOURCE_MAX_GLOBAL,
    );
    for (const lease of leases) lease.release();
    assert.equal(componentInstanceResourceCount(), 0);
    assert.equal(diagnostics.writes.length, 1);
    assert.equal(
      diagnostics.writes[0]?.cause_code,
      "component.resource_global_capacity_reached",
    );
  } finally {
    diagnostics.restore();
    disposeAllComponentInstanceResources();
  }
});

test("holder capacity bounds forgotten leases without recreating the resource", async () => {
  disposeAllComponentInstanceResources();
  const diagnostics = captureResourceDiagnostics();
  try {
    let factoryCalls = 0;
    const leases = Array.from(
      { length: COMPONENT_INSTANCE_RESOURCE_MAX_HOLDERS },
      () =>
        acquireComponentInstanceResource(
          "yichen.holder_capacity",
          "instance-holder-capacity",
          "test.shared_resource",
          () => {
            factoryCalls += 1;
            return { value: "shared", dispose: () => undefined };
          },
        ),
    );
    assert.equal(factoryCalls, 1);
    assert.throws(
      () =>
        acquireComponentInstanceResource(
          "yichen.holder_capacity",
          "instance-holder-capacity",
          "test.shared_resource",
          () => ({ value: "unexpected", dispose: () => undefined }),
        ),
      (error) => {
        assert.ok(error instanceof ComponentInstanceResourceError);
        assert.equal(error.code, "holder_capacity_exceeded");
        assert.equal(isComponentInstanceResourceCapacityError(error), true);
        return true;
      },
    );
    for (const lease of leases) lease.release();
    assert.equal(componentInstanceResourceCount(), 0);
    assert.equal(diagnostics.writes.length, 1);
    assert.deepEqual(
      {
        code: diagnostics.writes[0]?.code,
        componentId: diagnostics.writes[0]?.component_id,
        instanceId: diagnostics.writes[0]?.instance_id,
        causeCode: diagnostics.writes[0]?.cause_code,
      },
      {
        code: "component.resource_capacity_exceeded",
        componentId: "yichen.holder_capacity",
        instanceId: "instance-holder-capacity",
        causeCode: "component.resource_holder_capacity_reached",
      },
    );
    await Promise.resolve();
    assert.equal(captureNotificationHistory().length, 1);
  } finally {
    diagnostics.restore();
    disposeAllComponentInstanceResources();
  }
});

test("async disposal remains owned through teardown and blocks same-key recreation", async () => {
  disposeAllComponentInstanceResources();
  const deferred = createDeferred();
  const lease = acquireComponentInstanceResource(
    "yichen.async_dispose",
    "instance-async-dispose",
    "test.async_resource",
    () => ({ value: "first", dispose: () => deferred.promise }),
  );
  lease.release();

  assert.equal(componentInstanceResourceCount(), 1);
  assert.equal(componentInstanceResourceMetrics().disposingEntries, 1);
  disposeAllComponentInstanceResources();
  assert.equal(componentInstanceResourceMetrics().disposingEntries, 1);
  assert.throws(
    () =>
      acquireComponentInstanceResource(
        "yichen.async_dispose",
        "instance-async-dispose",
        "test.async_resource",
        () => ({ value: "replacement", dispose: () => undefined }),
      ),
    (error) => {
      assert.ok(error instanceof ComponentInstanceResourceError);
      assert.equal(error.code, "dispose_in_progress");
      assert.equal(isComponentInstanceResourceCapacityError(error), false);
      return true;
    },
  );

  deferred.resolve();
  await settleMicrotasks();
  assert.equal(componentInstanceResourceCount(), 0);
  const replacement = acquireComponentInstanceResource(
    "yichen.async_dispose",
    "instance-async-dispose",
    "test.async_resource",
    () => ({ value: "replacement", dispose: () => undefined }),
  );
  replacement.release();
});

test("unsettled disposers remain inside per-instance capacity", async () => {
  disposeAllComponentInstanceResources();
  const diagnostics = captureResourceDiagnostics();
  const deferreds = Array.from(
    { length: COMPONENT_INSTANCE_RESOURCE_MAX_PER_INSTANCE },
    () => createDeferred(),
  );
  try {
    for (const [index, deferred] of deferreds.entries()) {
      acquireComponentInstanceResource(
        "yichen.disposing_capacity",
        "instance-disposing-capacity",
        `test.disposing_${index}`,
        () => ({ value: index, dispose: () => deferred.promise }),
      ).release();
    }
    assert.equal(
      componentInstanceResourceMetrics().disposingEntries,
      COMPONENT_INSTANCE_RESOURCE_MAX_PER_INSTANCE,
    );
    assert.throws(
      () =>
        acquireComponentInstanceResource(
          "yichen.disposing_capacity",
          "instance-disposing-capacity",
          "test.disposing_overflow",
          () => ({ value: "overflow", dispose: () => undefined }),
        ),
      (error) => {
        assert.ok(error instanceof ComponentInstanceResourceError);
        assert.equal(error.code, "instance_capacity_exceeded");
        return true;
      },
    );
    assert.equal(diagnostics.writes.length, 1);
  } finally {
    for (const deferred of deferreds) deferred.resolve();
    await settleMicrotasks();
    diagnostics.restore();
    disposeAllComponentInstanceResources();
  }
});

test("unsettled disposers cannot cycle around global capacity", async () => {
  disposeAllComponentInstanceResources();
  const diagnostics = captureResourceDiagnostics();
  const deferreds = Array.from(
    { length: COMPONENT_INSTANCE_RESOURCE_MAX_GLOBAL },
    () => createDeferred(),
  );
  try {
    for (const [index, deferred] of deferreds.entries()) {
      acquireComponentInstanceResource(
        "yichen.disposing_global",
        `instance-disposing-global-${index}`,
        "test.disposing_global",
        () => ({ value: index, dispose: () => deferred.promise }),
      ).release();
    }
    assert.equal(
      componentInstanceResourceMetrics().disposingEntries,
      COMPONENT_INSTANCE_RESOURCE_MAX_GLOBAL,
    );
    assert.throws(
      () =>
        acquireComponentInstanceResource(
          "yichen.disposing_global",
          "instance-disposing-global-overflow",
          "test.disposing_global",
          () => ({ value: "overflow", dispose: () => undefined }),
        ),
      (error) =>
        error instanceof ComponentInstanceResourceError &&
        error.code === "global_capacity_exceeded",
    );
    assert.equal(diagnostics.writes.length, 1);
  } finally {
    for (const deferred of deferreds) deferred.resolve();
    await settleMicrotasks();
    diagnostics.restore();
    disposeAllComponentInstanceResources();
  }
});

test("dispose timeout is isolated but remains fail-closed until settlement", async () => {
  disposeAllComponentInstanceResources();
  const diagnostics = captureResourceDiagnostics();
  const deferred = createDeferred();
  try {
    acquireComponentInstanceResource(
      "yichen.dispose_timeout",
      "instance-dispose-timeout",
      "test.timed_resource",
      () => ({ value: "pending", dispose: () => deferred.promise }),
    ).release();
    await new Promise((resolve) =>
      globalThis.setTimeout(
        resolve,
        COMPONENT_INSTANCE_RESOURCE_DISPOSE_TIMEOUT_MS + 50,
      ),
    );

    assert.equal(componentInstanceResourceMetrics().disposingEntries, 1);
    assert.equal(componentInstanceResourceMetrics().timedOutDisposals, 1);
    assert.equal(componentInstanceResourceMetrics().disposeTimers, 0);
    assert.equal(diagnostics.writes.length, 1);
    assert.equal(
      diagnostics.writes[0]?.cause_code,
      "component.resource_dispose_timeout",
    );
    assert.throws(
      () =>
        acquireComponentInstanceResource(
          "yichen.dispose_timeout",
          "instance-dispose-timeout",
          "test.timed_resource",
          () => ({ value: "unsafe replacement", dispose: () => undefined }),
        ),
      (error) =>
        error instanceof ComponentInstanceResourceError &&
        error.code === "dispose_in_progress",
    );

    const isolated = acquireComponentInstanceResource(
      "yichen.dispose_timeout",
      "instance-dispose-timeout",
      "test.independent_resource",
      () => ({ value: "independent", dispose: () => undefined }),
    );
    isolated.release();
    assert.equal(componentInstanceResourceMetrics().disposingEntries, 1);
  } finally {
    deferred.resolve();
    await settleMicrotasks();
    diagnostics.restore();
    disposeAllComponentInstanceResources();
  }
  assert.equal(componentInstanceResourceCount(), 0);
});

test("factory failures recover but failed disposers remain quarantined", async () => {
  disposeAllComponentInstanceResources();
  assert.throws(
    () =>
      acquireComponentInstanceResource(
        "yichen.failure",
        "instance-failure",
        "test.factory_failure",
        () => {
          throw new Error("factory failed");
        },
      ),
    /factory failed/u,
  );
  assert.equal(componentInstanceResourceMetrics().pendingCreations, 0);
  assert.equal(componentInstanceResourceCount(), 0);

  assert.throws(
    () =>
      acquireComponentInstanceResource(
        "yichen.failure",
        "instance-failure",
        "test.factory_reentrant",
        () => {
          acquireComponentInstanceResource(
            "yichen.failure",
            "instance-failure",
            "test.factory_reentrant",
            () => ({ value: "nested", dispose: () => undefined }),
          );
          return { value: "outer", dispose: () => undefined };
        },
      ),
    (error) => {
      assert.ok(error instanceof ComponentInstanceResourceError);
      assert.equal(error.code, "reentrant_factory");
      return true;
    },
  );
  assert.equal(componentInstanceResourceMetrics().pendingCreations, 0);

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
      operation: "resource_dispose",
      phase: "shutdown",
      result: "degraded",
      retryable: false,
      correlation_id: request.correlation_id,
      trace_id: request.trace_id,
      component_id: request.component_id,
      instance_id: request.instance_id,
      cause_code: request.cause_code,
    } satisfies YichenDiagnosticRecord;
  });
  try {
    const failingDisposer = acquireComponentInstanceResource(
      "yichen.failure",
      "instance-failure",
      "test.disposer_failure",
      () => ({
        value: "first",
        dispose: () => {
          throw new Error("dispose failed");
        },
      }),
    );
    failingDisposer.release();
    assert.equal(componentInstanceResourceCount(), 1);
    assert.equal(componentInstanceResourceMetrics().failedDisposals, 1);
    let replacementFactoryCalls = 0;
    for (let attempt = 0; attempt < 64; attempt += 1) {
      assert.throws(
        () =>
          acquireComponentInstanceResource(
            "yichen.failure",
            "instance-failure",
            "test.disposer_failure",
            () => {
              replacementFactoryCalls += 1;
              return { value: "second", dispose: () => undefined };
            },
          ),
        (error) =>
          error instanceof ComponentInstanceResourceError &&
          error.code === "dispose_in_progress",
      );
    }
    assert.equal(replacementFactoryCalls, 0);

    const rejected = createDeferred();
    acquireComponentInstanceResource(
      "yichen.failure",
      "instance-failure",
      "test.rejected_disposer",
      () => ({ value: "rejected", dispose: () => rejected.promise }),
    ).release();
    rejected.reject(new Error("dispose rejected"));
    await settleMicrotasks();
    assert.equal(componentInstanceResourceMetrics().failedDisposals, 2);
    assert.equal(componentInstanceResourceMetrics().disposingEntries, 2);
    let rejectedReplacementCalls = 0;
    assert.throws(
      () =>
        acquireComponentInstanceResource(
          "yichen.failure",
          "instance-failure",
          "test.rejected_disposer",
          () => {
            rejectedReplacementCalls += 1;
            return { value: "unsafe", dispose: () => undefined };
          },
        ),
      (error) =>
        error instanceof ComponentInstanceResourceError &&
        error.code === "dispose_in_progress",
    );
    assert.equal(rejectedReplacementCalls, 0);
    disposeAllComponentInstanceResources();
    assert.equal(componentInstanceResourceMetrics().disposingEntries, 2);

    assert.equal(writes.length, 2);
    assert.deepEqual(writes[0], {
      contract_version: 1,
      code: "component.resource_dispose_failed",
      correlation_id: (writes[0] as { correlation_id: string }).correlation_id,
      trace_id: null,
      component_id: "yichen.failure",
      instance_id: "instance-failure",
      cause_code: "component.resource_dispose_threw",
    });
    assert.equal(
      (writes[1] as { cause_code: string }).cause_code,
      "component.resource_dispose_rejected",
    );
  } finally {
    restore();
  }
});

function captureResourceDiagnostics() {
  clearNotificationHistory();
  const writes: Parameters<
    Parameters<typeof installYichenDiagnosticsTestBridge>[0]
  >[0][] = [];
  const restore = installYichenDiagnosticsTestBridge(async (request) => {
    writes.push(request);
    const capacity = request.code === "component.resource_capacity_exceeded";
    return {
      contract_version: 1,
      sequence: writes.length,
      recorded_at_unix_ms: 1,
      code: request.code,
      severity: capacity ? "warning" : "error",
      subsystem: "component_runtime",
      operation: capacity ? "resource_acquire" : "resource_dispose",
      phase: capacity ? "runtime" : "shutdown",
      result: capacity ? "failed" : "degraded",
      retryable: capacity,
      correlation_id: request.correlation_id,
      trace_id: request.trace_id,
      component_id: request.component_id,
      instance_id: request.instance_id,
      cause_code: request.cause_code,
    } satisfies YichenDiagnosticRecord;
  });
  return {
    writes,
    restore: () => {
      restore();
      clearNotificationHistory();
    },
  };
}

function createDeferred() {
  let resolve: () => void = () => undefined;
  let reject: (error: unknown) => void = () => undefined;
  const promise = new Promise<void>((complete, fail) => {
    resolve = complete;
    reject = fail;
  });
  return { promise, reject, resolve };
}

async function settleMicrotasks(): Promise<void> {
  await Promise.resolve();
  await Promise.resolve();
}
