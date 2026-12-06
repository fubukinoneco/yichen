import assert from "node:assert/strict";
import test from "node:test";

import {
  acquireComponentInstanceResource,
  disposeAllComponentInstanceResources,
} from "../src/components/component-instance-resource-owner.js";
import { registerComponentProjectionHandoff } from "../src/components/component-projection-handoff.js";
import { Live2dRuntime } from "../src/modules/live2d/live2d-runtime.js";
import {
  canonicalRuntimeLifecycleKey,
  createComponentRuntimeLifecycleAdapter,
  createReloadingSurfaceRuntimeLifecycleAdapter,
  destroyRuntimeLifecycleOwner,
  RuntimeLifecycleAdapterError,
  type RuntimeLifecycleKey,
  reconcileRuntimeExecutionBudget,
  reconcileRuntimePresentationBudget,
  registerRuntimeLifecycleAdapter,
  releaseRuntimeLifecycleOwnerState,
  releaseRuntimePresentationSurfaceState,
  runtimeLifecycleAdapterMetrics,
  synchronizeRuntimeLifecycleAdapter,
} from "../src/windows/runtime-lifecycle-adapter.js";
import {
  resolveRuntimeLifecycleWindow,
  runtimeLifecycleHostEffectsForWindow,
} from "../src/windows/runtime-lifecycle-window-policy.js";
import type { DesktopWindowRecord } from "../src/windows/window-state.js";

const componentKey = (ownerId: string): RuntimeLifecycleKey => ({
  kind: "component",
  subjectId: "yichen.research_reader",
  ownerId,
});

test("adapter keys require a registered component or module declaration", () => {
  assert.throws(
    () =>
      canonicalRuntimeLifecycleKey({
        kind: "component",
        subjectId: "yichen.unregistered",
        ownerId: "instance-unknown",
      }),
    (error: unknown) =>
      error instanceof RuntimeLifecycleAdapterError &&
      error.code === "subject_not_registered",
  );
});

test("window lifecycle policy is declaration-backed for components and modules", () => {
  const component = testWindow({
    kind: "component_view",
    contextRef: "reader-window-instance",
    bindingId: "reader-binding",
    bindingRevision: 1,
    instanceId: "reader-window-instance",
    componentId: "yichen.research_reader",
    viewId: "reader.main",
    desktopSessionId: "desktop-a",
    renderTarget: "webview",
    viewportStyleId: "reader.default",
    styleProfileRef: "reader.default",
    businessObjectRef: null,
  });
  const conversation = testWindow({
    kind: "ai_conversation",
    contextRef: "system.ai-conversation",
  });
  const pixelRoom = testWindow({
    kind: "fixed_module",
    contextRef: "system.pixel_room",
  });
  const browser = testWindow({
    kind: "browser",
    contextRef: "browser-instance-1",
    browserUrl: "https://example.com",
  });

  assert.deepEqual(resolveRuntimeLifecycleWindow(component)?.key, {
    kind: "component",
    subjectId: "yichen.research_reader",
    ownerId: "reader-window-instance",
  });
  assert.equal(
    resolveRuntimeLifecycleWindow(conversation)?.registration.policy
      .executionOwner,
    "application",
  );
  assert.equal(
    resolveRuntimeLifecycleWindow(pixelRoom)?.registration.policy
      .executionOwner,
    "projection_leases",
  );
  assert.equal(
    resolveRuntimeLifecycleWindow(browser)?.registration.policy.closeBehavior,
    "freeze_reload_surface",
  );

  assert.equal(
    runtimeLifecycleHostEffectsForWindow(component, "desktop-b"),
    "disconnected",
  );
  assert.equal(
    runtimeLifecycleHostEffectsForWindow(browser, "desktop-b"),
    "disconnected",
  );
  assert.equal(
    runtimeLifecycleHostEffectsForWindow(conversation, "desktop-b"),
    "connected",
  );
  assert.equal(
    runtimeLifecycleHostEffectsForWindow(pixelRoom, "desktop-b"),
    "disconnected",
  );
});

test("module aliases share one token-safe runtime adapter owner", async () => {
  const aliasKey: RuntimeLifecycleKey = {
    kind: "module",
    subjectId: "server.beichen_chat",
    ownerId: "conversation-application",
  };
  const canonicalKey: RuntimeLifecycleKey = {
    ...aliasKey,
    subjectId: "server.conversation",
  };
  assert.deepEqual(canonicalRuntimeLifecycleKey(aliasKey), canonicalKey);

  const calls: string[] = [];
  const unregisterOld = registerRuntimeLifecycleAdapter(aliasKey, {
    setExecutionBudget: () => {
      calls.push("old");
    },
  });
  const unregisterCurrent = registerRuntimeLifecycleAdapter(canonicalKey, {
    setExecutionBudget: (budget) => {
      calls.push(`current:${budget}`);
    },
  });
  unregisterOld();

  assert.equal(
    await reconcileRuntimeExecutionBudget(canonicalKey, "running", {
      generation: 1,
      reason: "projection_open",
    }),
    "applied",
  );
  assert.deepEqual(calls, ["current:running"]);

  unregisterCurrent();
  await releaseRuntimeLifecycleOwnerState(canonicalKey);
});

test("a desired budget is replayed when its optional adapter mounts later", async () => {
  const key = componentKey("reader-deferred-adapter");
  assert.equal(
    await reconcileRuntimeExecutionBudget(key, "frozen", {
      generation: 1,
      reason: "desktop_switch",
    }),
    "deferred",
  );
  assert.equal(runtimeLifecycleAdapterMetrics().pendingTargets, 1);

  const calls: string[] = [];
  const unregister = registerRuntimeLifecycleAdapter(key, {
    setExecutionBudget: (budget) => {
      calls.push(budget);
    },
  });
  await synchronizeRuntimeLifecycleAdapter(key);
  assert.deepEqual(calls, ["frozen"]);

  unregister();
  await releaseRuntimeLifecycleOwnerState(key);
});

test("execution transitions serialize and a superseded completion stays stale", async () => {
  const key = componentKey("reader-serialized-adapter");
  let releaseFirst: (() => void) | undefined;
  const firstBlocked = new Promise<void>((resolve) => {
    releaseFirst = resolve;
  });
  let signalStarted: (() => void) | undefined;
  const firstStarted = new Promise<void>((resolve) => {
    signalStarted = resolve;
  });
  const calls: string[] = [];
  const unregister = registerRuntimeLifecycleAdapter(key, {
    setExecutionBudget: async (budget) => {
      calls.push(budget);
      if (budget === "running") {
        signalStarted?.();
        await firstBlocked;
      }
    },
  });

  const first = reconcileRuntimeExecutionBudget(key, "running", {
    generation: 1,
    reason: "projection_open",
  });
  await firstStarted;
  const second = reconcileRuntimeExecutionBudget(key, "frozen", {
    generation: 2,
    reason: "projection_close",
  });
  releaseFirst?.();

  assert.equal(await first, "stale");
  assert.equal(await second, "applied");
  assert.deepEqual(calls, ["running", "frozen"]);
  assert.equal(
    await reconcileRuntimeExecutionBudget(key, "running", {
      generation: 1,
      reason: "projection_open",
    }),
    "stale",
  );
  assert.throws(
    () =>
      reconcileRuntimeExecutionBudget(key, "running", {
        generation: 2,
        reason: "projection_expand",
      }),
    (error: unknown) =>
      error instanceof RuntimeLifecycleAdapterError &&
      error.code === "generation_conflict",
  );

  unregister();
  await releaseRuntimeLifecycleOwnerState(key);
});

test("presentation budgets are independent for primary and preview surfaces", async () => {
  const key = componentKey("reader-presentation-adapter");
  const calls: string[] = [];
  const unregister = registerRuntimeLifecycleAdapter(key, {
    setPresentationBudget: (surfaceId, budget) => {
      calls.push(`${surfaceId}:${budget}`);
    },
  });

  assert.equal(
    await reconcileRuntimePresentationBudget(key, "projection-a", "parked", {
      generation: 1,
      reason: "projection_minimize",
    }),
    "applied",
  );
  assert.equal(
    await reconcileRuntimePresentationBudget(key, "preview-host", "preview", {
      generation: 1,
      reason: "preview_open",
    }),
    "applied",
  );
  assert.deepEqual(calls, ["projection-a:parked", "preview-host:preview"]);
  assert.equal(runtimeLifecycleAdapterMetrics().surfaces, 2);

  await releaseRuntimePresentationSurfaceState(key, "preview-host");
  assert.equal(runtimeLifecycleAdapterMetrics().surfaces, 1);
  unregister();
  await releaseRuntimeLifecycleOwnerState(key);
});

test("reload-surface policy unloads only an explicitly closed browser surface", async () => {
  const key: RuntimeLifecycleKey = {
    kind: "module",
    subjectId: "system.browser",
    ownerId: "browser-runtime-1",
  };
  const presentationCalls: string[] = [];
  let unloadCalls = 0;
  const unregister = registerRuntimeLifecycleAdapter(
    key,
    createReloadingSurfaceRuntimeLifecycleAdapter(key, {
      setPresentationBudget: (surfaceId, budget) => {
        presentationCalls.push(`${surfaceId}:${budget}`);
      },
      unloadSurface: () => {
        unloadCalls += 1;
      },
    }),
  );

  assert.equal(
    await reconcileRuntimePresentationBudget(
      key,
      "browser-projection",
      "detached",
      { generation: 1, reason: "desktop_switch" },
    ),
    "applied",
  );
  assert.equal(unloadCalls, 0);
  assert.equal(
    await reconcileRuntimePresentationBudget(
      key,
      "browser-projection",
      "unloaded",
      { generation: 2, reason: "projection_close" },
    ),
    "applied",
  );
  assert.equal(unloadCalls, 1);
  assert.deepEqual(presentationCalls, ["browser-projection:detached"]);

  unregister();
  await releaseRuntimeLifecycleOwnerState(key);
});

test("Live2D presentation parking stops and resumes its private ticker", () => {
  const calls: string[] = [];
  const runtime = new Live2dRuntime();
  (
    runtime as unknown as {
      app: {
        ticker: Readonly<{ start: () => void; stop: () => void }>;
      };
    }
  ).app = {
    ticker: {
      start: () => calls.push("start"),
      stop: () => calls.push("stop"),
    },
  };

  runtime.setPresentationActive(false);
  runtime.setPresentationActive(true);
  assert.deepEqual(calls, ["stop", "start"]);
});

test("standard component adapter freezes without disposing its instance owner", async () => {
  disposeAllComponentInstanceResources();
  const instanceId = "reader-standard-adapter";
  const key = componentKey(instanceId);
  const handoffs: Array<
    Readonly<{
      executionDisposition: string;
      resourceDisposition: string;
      reason: string;
    }>
  > = [];
  const operations: string[] = [];
  let disposeCalls = 0;
  const resource = acquireComponentInstanceResource(
    "yichen.research_reader",
    instanceId,
    "reader.test_session",
    () => ({
      value: { page: 3 },
      dispose: () => {
        disposeCalls += 1;
      },
    }),
  );
  const unregisterHandoff = registerComponentProjectionHandoff(
    "yichen.research_reader",
    instanceId,
    (context) => {
      handoffs.push(context);
    },
  );
  const unregisterAdapter = registerRuntimeLifecycleAdapter(
    key,
    createComponentRuntimeLifecycleAdapter("yichen.research_reader", instanceId, {
      freeze: () => {
        operations.push("freeze");
      },
      thaw: () => {
        operations.push("thaw");
      },
    }),
  );

  assert.equal(
    await reconcileRuntimeExecutionBudget(key, "frozen", {
      generation: 1,
      reason: "projection_close",
    }),
    "applied",
  );
  resource.release();
  await Promise.resolve();
  assert.equal(disposeCalls, 0);

  assert.equal(
    await reconcileRuntimeExecutionBudget(key, "running", {
      generation: 2,
      reason: "projection_open",
    }),
    "applied",
  );
  const resumed = acquireComponentInstanceResource<{ page: number }>(
    "yichen.research_reader",
    instanceId,
    "reader.test_session",
    () => {
      throw new Error("the retained reader session must be adopted");
    },
  );
  assert.equal(resumed.value.page, 3);
  resumed.release();
  assert.equal(disposeCalls, 1);
  assert.deepEqual(operations, ["freeze", "thaw"]);
  assert.deepEqual(handoffs, [
    {
      executionDisposition: "suspend",
      resourceDisposition: "retain_instance",
      reason: "instance_freeze",
    },
    {
      executionDisposition: "continue",
      resourceDisposition: "transfer",
      reason: "instance_thaw",
    },
  ]);

  unregisterAdapter();
  unregisterHandoff();
  await releaseRuntimeLifecycleOwnerState(key);
  disposeAllComponentInstanceResources();
});

test("a deferred destroy replays once and makes later budgets stale", async () => {
  const key = componentKey("reader-destroy-adapter");
  assert.equal(
    await destroyRuntimeLifecycleOwner(key, {
      generation: 4,
      reason: "instance_destroy",
    }),
    "deferred",
  );
  let destroys = 0;
  const unregister = registerRuntimeLifecycleAdapter(key, {
    destroy: () => {
      destroys += 1;
    },
  });
  await synchronizeRuntimeLifecycleAdapter(key);
  assert.equal(destroys, 1);
  assert.equal(
    await reconcileRuntimeExecutionBudget(key, "running", {
      generation: 5,
      reason: "projection_open",
    }),
    "stale",
  );

  unregister();
  await releaseRuntimeLifecycleOwnerState(key);
});

function testWindow(
  content: Readonly<
    Record<string, unknown> & { kind: DesktopWindowRecord["kind"] }
  >,
): DesktopWindowRecord {
  return {
    ...content,
    id: `window-${content.kind}`,
    title: content.kind,
    rect: { x: 0, y: 0, width: 640, height: 480 },
    minWidth: 320,
    minHeight: 240,
    desktopId: "desktop-a",
    presentation: "closed",
    hidden: true,
    zIndex: 1,
    maximized: false,
    restoreRect: null,
    maxWidth: null,
    maxHeight: null,
    resizable: true,
    locked: false,
  } as DesktopWindowRecord;
}
