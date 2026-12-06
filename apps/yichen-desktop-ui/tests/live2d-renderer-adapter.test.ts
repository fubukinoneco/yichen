import assert from "node:assert/strict";
import test from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";

import {
  type AiAvatarCommitPayload,
  type AiAvatarRuntimeOperationContext,
  AiAvatarSurfaceReadyGate,
  createLive2dRendererAdapter,
  defaultAiAvatarSettings,
  type Live2dRendererHostPort,
} from "../src/modules/ai-avatar/index.js";
import type { Live2dSettings } from "../src/modules/live2d/contracts.js";
import { defaultLive2dSettings } from "../src/modules/live2d/settings.js";
import {
  applyAiAvatarBubbleWindows,
  applyLive2dWindow,
} from "../src/platform/live2d-runtime.js";

const PERSON_ID = "b".repeat(64);
const MANAGED_MODEL_ID = "managed.test-model";
const managedSettings = { ...defaultLive2dSettings, modelId: MANAGED_MODEL_ID };
const managedRuntime = {
  resolveManagedRuntime: async (mode: "live2d" | "vrm3d" | "desktopPet") => ({
    schemaVersion: 1,
    mode,
    id: "test-model",
    format: "live2d-cubism3",
    entryFile: "fixture.model3.json",
    entryUrl: "yichen-avatar://localhost/live2d/test-model/fixture.model3.json",
  }),
};
const LIVE2D_PAYLOAD: AiAvatarCommitPayload = {
  schemaVersion: 1,
  personId: PERSON_ID,
  settings: {
    ...defaultAiAvatarSettings,
    enabled: true,
    selectedMode: "live2d",
    modeSettings: {
      ...defaultAiAvatarSettings.modeSettings,
      live2d: {
        ...defaultAiAvatarSettings.modeSettings.live2d,
        modelId: MANAGED_MODEL_ID,
        useGpu: true,
      },
    },
  },
  runtime: {
    effectiveMode: "live2d",
    backend: {
      requestedBackend: "gpu",
      effectiveBackend: "gpu",
      supportsHardwareGpu: true,
      fallbackReason: null,
    },
  },
};

test("surface ready gate ignores stale generations and rejects a closed window", async () => {
  const gate = new AiAvatarSurfaceReadyGate();
  const ready = gate.wait({ sessionOwner: "native:8", generation: 4 });
  assert.equal(
    gate.accept({
      sessionOwner: "native:8",
      generation: 3,
      status: "ready",
    }),
    false,
  );
  assert.equal(gate.pendingCount(), 1);
  assert.equal(
    gate.accept({
      sessionOwner: "native:8",
      generation: 4,
      status: "ready",
    }),
    true,
  );
  await ready;

  const closed = gate.wait({ sessionOwner: "native:8", generation: 5 });
  gate.rejectAll("live2d.surface_window_closed");
  await assert.rejects(closed, /live2d.surface_window_closed/);
});

function context(
  generation: number,
  controller = new AbortController(),
): AiAvatarRuntimeOperationContext {
  return {
    generation,
    runtime: LIVE2D_PAYLOAD.runtime,
    lifetimeSignal: controller.signal,
    operationSignal: controller.signal,
    isCurrent: () => !controller.signal.aborted,
  };
}

test("Live2D adapter owns apply, update, and close through one host port", async () => {
  const events: string[] = [];
  let statusHandler:
    | ((status: {
        status: "ready" | "failed";
        sessionOwner?: string;
        generation?: number;
      }) => void)
    | null = null;
  const host: Live2dRendererHostPort = {
    applyWindow: async (settings) => {
      events.push(`apply:${settings.enabled}:${settings.modelId}`);
      if (settings.runtimeGeneration === 1) {
        statusHandler?.({
          status: "ready",
          sessionOwner: settings.runtimeSessionOwner ?? "missing",
          generation: settings.runtimeGeneration,
        });
      }
    },
    closeWindow: async () => {
      events.push("close");
    },
    listenOverlayStatus: async (handler) => {
      statusHandler = handler;
      return () => {
        statusHandler = null;
      };
    },
    listenWindowClosed: async () => () => undefined,
  };
  const adapter = createLive2dRendererAdapter(
    () => ({ ...managedSettings, enabled: false }),
    host,
    managedRuntime,
  );

  await adapter.start(LIVE2D_PAYLOAD, context(1));
  await adapter.update(LIVE2D_PAYLOAD, context(2));
  await adapter.stop(context(3));
  await adapter.release(context(3));
  assert.deepEqual(events, [`apply:true:${MANAGED_MODEL_ID}`, `apply:true:${MANAGED_MODEL_ID}`, "close"]);
});

test("Live2D adapter resolves a managed package only after activation and injects its controlled URL", async () => {
  let statusHandler:
    | ((status: {
        status: "ready" | "failed";
        sessionOwner?: string;
        generation?: number;
      }) => void)
    | null = null;
  const capture: { applied: Live2dSettings[] } = { applied: [] };
  const resolved: string[] = [];
  let selectedModelId = "managed.custom_hiyori";
  const adapter = createLive2dRendererAdapter(
    () => ({
      ...defaultLive2dSettings,
      modelId: selectedModelId,
      runtimeModelPath: null,
    }),
    {
      applyWindow: async (settings) => {
        capture.applied.push(settings);
        statusHandler?.({
          status: "ready",
          sessionOwner: settings.runtimeSessionOwner ?? "missing",
          generation: settings.runtimeGeneration,
        });
      },
      closeWindow: async () => undefined,
      listenOverlayStatus: async (handler) => {
        statusHandler = handler;
        return () => {
          statusHandler = null;
        };
      },
      listenWindowClosed: async () => () => undefined,
    },
    {
      resolveManagedRuntime: async (mode, modelId) => {
        resolved.push(`${mode}:${modelId}`);
        return {
          schemaVersion: 1,
          mode,
          id: "custom_hiyori",
          format: "live2d-cubism3",
          entryFile: "custom.model3.json",
          entryUrl:
            "yichen-avatar://localhost/live2d/custom_hiyori/custom.model3.json",
        };
      },
    },
  );

  await adapter.start(LIVE2D_PAYLOAD, context(11));
  selectedModelId = "hiyori";
  await assert.rejects(adapter.update(LIVE2D_PAYLOAD, context(12)), /model_selection_required/u);
  assert.deepEqual(resolved, ["live2d:managed.custom_hiyori"]);
  assert.equal(
    capture.applied[0]?.runtimeModelPath,
    "yichen-avatar://localhost/live2d/custom_hiyori/custom.model3.json",
  );
  assert.equal(capture.applied[0]?.runtimeGeneration, 11);
  assert.equal(capture.applied.length, 1);
});

test("Live2D adapter rejects a CPU-labelled request instead of faking a backend", async () => {
  const adapter = createLive2dRendererAdapter(() => defaultLive2dSettings, {
    applyWindow: async () => undefined,
    closeWindow: async () => undefined,
    listenOverlayStatus: async () => () => undefined,
    listenWindowClosed: async () => () => undefined,
  });
  const cpuContext: AiAvatarRuntimeOperationContext = {
    ...context(1),
    runtime: {
      effectiveMode: "live2d",
      backend: {
        requestedBackend: "cpu",
        effectiveBackend: "cpu",
        supportsHardwareGpu: true,
        fallbackReason: null,
      },
    },
  };
  await assert.rejects(
    adapter.start(LIVE2D_PAYLOAD, cpuContext),
    /live2d.runtime_selection_invalid/,
  );
});

test("Live2D force-stop closes again after a pending native apply settles", async () => {
  const events: string[] = [];
  let finishApply: (() => void) | null = null;
  let markApplyStarted: (() => void) | undefined;
  const applyStarted = new Promise<void>((resolve) => { markApplyStarted = resolve; });
  const applyGate = new Promise<void>((resolve) => {
    finishApply = resolve;
  });
  const host: Live2dRendererHostPort = {
    applyWindow: async (_settings: Live2dSettings) => {
      events.push("apply-start");
      markApplyStarted?.();
      await applyGate;
      events.push("apply-finished");
    },
    closeWindow: async () => {
      events.push("close");
    },
    listenOverlayStatus: async () => () => undefined,
    listenWindowClosed: async () => () => undefined,
  };
  const adapter = createLive2dRendererAdapter(
    () => managedSettings,
    host,
    managedRuntime,
  );
  const startController = new AbortController();
  const start = adapter.start(LIVE2D_PAYLOAD, context(1, startController));
  await applyStarted;
  startController.abort();
  await assert.rejects(start, /live2d.runtime_aborted/);

  const force = adapter.forceStop(context(2));
  await Promise.resolve();
  (finishApply as (() => void) | null)?.();
  await applyGate;
  await force;
  assert.ok(events.filter((event) => event === "close").length >= 2);
  assert.ok(events.lastIndexOf("close") > events.indexOf("apply-finished"));
});

test("Live2D registers a generation-scoped first-frame waiter before apply and rejects render failure", async () => {
  let statusHandler:
    | ((status: {
        status: "ready" | "failed";
        message?: string;
        sessionOwner?: string;
        generation?: number;
      }) => void)
    | null = null;
  let listenerInstalled = false;
  const adapter = createLive2dRendererAdapter(() => managedSettings, {
    applyWindow: async (settings) => {
      assert.equal(listenerInstalled, true);
      statusHandler?.({
        status: "failed",
        message: "live2d.first_frame_failed",
        sessionOwner: settings.runtimeSessionOwner ?? "missing",
        generation: settings.runtimeGeneration,
      });
    },
    closeWindow: async () => undefined,
    listenOverlayStatus: async (handler) => {
      listenerInstalled = true;
      statusHandler = handler;
      return () => {
        statusHandler = null;
      };
    },
    listenWindowClosed: async () => () => undefined,
  }, managedRuntime);
  await assert.rejects(
    adapter.start(LIVE2D_PAYLOAD, context(1)),
    /live2d.first_frame_failed/,
  );
});

test("Live2D idle-motion remount waits for its own generation-scoped frame", async () => {
  let idleMotion = false;
  const capture: {
    settings?: Live2dSettings;
    status?: (status: {
      status: "ready" | "failed";
      sessionOwner?: string;
      generation?: number;
    }) => void;
  } = {};
  const secondApply = { resolve: null as (() => void) | null };
  const secondApplyStarted = new Promise<void>((resolve) => {
    secondApply.resolve = resolve;
  });
  const adapter = createLive2dRendererAdapter(
    () => ({ ...managedSettings, idleMotion }),
    {
      applyWindow: async (settings) => {
        capture.settings = settings;
        if (settings.runtimeGeneration === 1) {
          capture.status?.({
            status: "ready",
            sessionOwner: settings.runtimeSessionOwner ?? "missing",
            generation: settings.runtimeGeneration,
          });
        } else if (settings.runtimeGeneration === 2) {
          secondApply.resolve?.();
        }
      },
      closeWindow: async () => undefined,
      listenOverlayStatus: async (handler) => {
        capture.status = handler;
        return () => {
          delete capture.status;
        };
      },
      listenWindowClosed: async () => () => undefined,
    },
    managedRuntime,
  );
  await adapter.start(LIVE2D_PAYLOAD, context(1));

  idleMotion = true;
  let updateSettled = false;
  const remount = adapter.update(LIVE2D_PAYLOAD, context(2)).then(() => {
    updateSettled = true;
  });
  await secondApplyStarted;
  assert.equal(updateSettled, false);
  const remountSettings = capture.settings;
  assert.notEqual(remountSettings, undefined);
  capture.status?.({
    status: "ready",
    sessionOwner: remountSettings?.runtimeSessionOwner ?? "missing",
    generation: remountSettings?.runtimeGeneration ?? 0,
  });
  await remount;
  assert.equal(updateSettled, true);
});

test("shared bubbles do not send an unresolved model before the managed Live2D renderer", async () => {
  const previousWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
  const previousIsTauri = Object.getOwnPropertyDescriptor(globalThis, "isTauri");
  Object.defineProperty(globalThis, "window", { value: globalThis, configurable: true });
  Object.defineProperty(globalThis, "isTauri", { value: true, configurable: true });
  const calls: string[] = [];
  const entryUrl = "http://yichen-avatar.localhost/live2d/hiyori/hiyori_pro_t11.model3.json";
  const settings = {
    ...defaultLive2dSettings,
    modelId: "managed.hiyori",
    enabled: true,
    runtimeSessionOwner: "native:8",
    runtimeGeneration: 23,
  };
  try {
    mockIPC((command, payload) => {
      calls.push(command);
      switch (command) {
        case "live2d_lifecycle_begin": return 8;
        case "ai_avatar_model_runtime_resolve":
          assert.deepEqual(payload, { mode: "live2d", modelId: "hiyori" });
          return {
            schemaVersion: 1,
            mode: "live2d",
            id: "hiyori",
            format: "live2d-cubism3",
            entryFile: "hiyori_pro_t11.model3.json",
            entryUrl,
          };
        case "live2d_bubbles_apply":
        case "live2d_window_apply": {
          const sent = (payload as { settings: Live2dSettings }).settings;
          const bubbleOnly = command === "live2d_bubbles_apply";
          assert.deepEqual(sent, {
            ...settings,
            modelId: bubbleOnly ? "hiyori" : "managed.hiyori",
            runtimeModelPath: bubbleOnly ? null : entryUrl,
          });
          return undefined;
        }
        default: assert.fail(`Unexpected IPC: ${command}`);
      }
    });
    await applyAiAvatarBubbleWindows(settings, 23);
    await applyLive2dWindow(settings);
    assert.deepEqual(calls, [
      "live2d_lifecycle_begin",
      "live2d_bubbles_apply",
      "ai_avatar_model_runtime_resolve",
      "live2d_window_apply",
    ]);
    assert.equal(settings.modelId, "managed.hiyori");
  } finally {
    clearMocks();
    if (previousWindow === undefined) Reflect.deleteProperty(globalThis, "window");
    else Object.defineProperty(globalThis, "window", previousWindow);
    if (previousIsTauri === undefined) Reflect.deleteProperty(globalThis, "isTauri");
    else Object.defineProperty(globalThis, "isTauri", previousIsTauri);
  }
});
