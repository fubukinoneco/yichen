import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";

import {
  type AiAvatarCommitPayload,
  type AiAvatarRuntimeLostDetail,
  type AiAvatarRuntimeOperationContext,
  createDesktopPetRendererAdapter,
  createLive2dRendererAdapter,
  type DesktopPetRendererHostPort,
  type DesktopPetSurfaceState,
  defaultAiAvatarSettings,
  type Live2dRendererHostPort,
} from "../src/modules/ai-avatar/index.js";
import {
  isActiveAiAvatarRuntimeLostDetail,
  isCurrentAiAvatarWindowClose,
  normalizeAiAvatarRuntimeLostDetail,
} from "../src/modules/ai-avatar/runtime-lost.js";
import type {
  Live2dOverlayRuntimeStatus,
  Live2dSettings,
} from "../src/modules/live2d/contracts.js";
import { defaultLive2dSettings } from "../src/modules/live2d/settings.js";
import {
  type Live2dSurfaceRuntimeIdentity,
  normalizeLive2dClosedIdentity,
} from "../src/platform/live2d-runtime.js";

const PERSON_ID = "f".repeat(64);
const managedSettings = { ...defaultLive2dSettings, modelId: "managed.fixture" };
const managedRuntime = {
  resolveManagedRuntime: async (mode: "live2d" | "vrm3d" | "desktopPet") => ({
    schemaVersion: 1,
    mode,
    id: "fixture",
    format: "live2d-cubism3",
    entryFile: "fixture.model3.json",
    entryUrl: "yichen-avatar://localhost/live2d/fixture/fixture.model3.json",
  }),
};

const DESKTOP_PET_PAYLOAD: AiAvatarCommitPayload = {
  schemaVersion: 1,
  personId: PERSON_ID,
  settings: {
    ...defaultAiAvatarSettings,
    enabled: true,
    selectedMode: "desktopPet",
  },
  runtime: {
    effectiveMode: "desktop_pet",
    backend: {
      requestedBackend: "cpu",
      effectiveBackend: "cpu",
      supportsHardwareGpu: false,
      fallbackReason: null,
    },
  },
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
        modelId: managedSettings.modelId,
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

function operationContext(
  payload: AiAvatarCommitPayload,
  generation: number,
  controller = new AbortController(),
): AiAvatarRuntimeOperationContext {
  return {
    generation,
    runtime: payload.runtime,
    lifetimeSignal: controller.signal,
    operationSignal: controller.signal,
    isCurrent: () => !controller.signal.aborted,
  };
}

test("runtime-lost details are bounded fixed renderer identities", () => {
  assert.deepEqual(
    normalizeAiAvatarRuntimeLostDetail({
      mode: "desktop_pet",
      sessionOwner: "native:7",
      generation: 11,
      reason: "desktop_pet.surface_window_closed",
      ignored: true,
    }),
    {
      mode: "desktop_pet",
      sessionOwner: "native:7",
      generation: 11,
      reason: "desktop_pet.surface_window_closed",
    },
  );
  for (const invalid of [
    null,
    {},
    { mode: "off", sessionOwner: "native:7", generation: 1, reason: "lost" },
    { mode: "live2d", sessionOwner: "", generation: 1, reason: "lost" },
    {
      mode: "live2d",
      sessionOwner: "native:7",
      generation: 0,
      reason: "lost",
    },
    {
      mode: "vrm3d",
      sessionOwner: "native:7",
      generation: 1,
      reason: "",
    },
  ]) {
    assert.equal(normalizeAiAvatarRuntimeLostDetail(invalid), null);
  }
});

test("runtime-lost routing accepts only the wanted active identity", () => {
  const detail = {
    mode: "desktop_pet" as const,
    sessionOwner: "native:4",
    generation: 12,
    reason: "desktop_pet.runtime_lost",
  };
  const active = {
    mode: "desktop_pet" as const,
    sessionOwner: "native:4",
    generation: 12,
  };
  assert.equal(isActiveAiAvatarRuntimeLostDetail(detail, active, true), true);
  assert.equal(isActiveAiAvatarRuntimeLostDetail(detail, active, false), false);
  assert.equal(
    isActiveAiAvatarRuntimeLostDetail(
      { ...detail, generation: 11 },
      active,
      true,
    ),
    false,
  );
  assert.equal(
    isActiveAiAvatarRuntimeLostDetail(
      { ...detail, mode: "live2d" },
      active,
      true,
    ),
    false,
  );
});

test("native closed payloads require an exact bounded runtime identity", () => {
  assert.deepEqual(
    normalizeLive2dClosedIdentity({
      sessionOwner: "native:3",
      runtimeGeneration: 8,
    }),
    { sessionOwner: "native:3", generation: 8 },
  );
  assert.equal(normalizeLive2dClosedIdentity(null), null);
  assert.equal(
    normalizeLive2dClosedIdentity({
      sessionOwner: "native:3",
      runtimeGeneration: 0,
    }),
    null,
  );
  assert.equal(
    normalizeLive2dClosedIdentity({
      sessionOwner: "",
      runtimeGeneration: 8,
    }),
    null,
  );
});

test("window close requests affect only the exact active surface generation", () => {
  const identity = { sessionOwner: "native:3", generation: 8 };
  assert.equal(
    isCurrentAiAvatarWindowClose(
      identity,
      { mode: "live2d", generation: 8 },
      true,
    ),
    true,
  );
  assert.equal(
    isCurrentAiAvatarWindowClose(
      identity,
      { mode: "desktop_pet", generation: 8 },
      true,
    ),
    true,
  );
  assert.equal(
    isCurrentAiAvatarWindowClose(
      identity,
      { mode: "vrm3d", generation: 8 },
      true,
    ),
    false,
  );
  assert.equal(
    isCurrentAiAvatarWindowClose(
      identity,
      { mode: "live2d", generation: 9 },
      true,
    ),
    false,
  );
  assert.equal(
    isCurrentAiAvatarWindowClose(
      identity,
      { mode: "desktop_pet", generation: 8 },
      false,
    ),
    false,
  );
  assert.equal(
    isCurrentAiAvatarWindowClose(
      identity,
      { mode: "live2d", generation: 8 },
      false,
    ),
    true,
  );
  assert.equal(
    isCurrentAiAvatarWindowClose(null, { mode: "live2d", generation: 8 }, true),
    false,
  );
});

test("a stale desktop-pet close cannot reject a newer first-frame waiter", async () => {
  let status: ((value: Live2dOverlayRuntimeStatus) => void) | null = null;
  let closed: ((identity: Live2dSurfaceRuntimeIdentity | null) => void) | null =
    null;
  let resolveActive!: (state: DesktopPetSurfaceState) => void;
  const activePublished = new Promise<DesktopPetSurfaceState>((resolve) => {
    resolveActive = resolve;
  });
  const lost: AiAvatarRuntimeLostDetail[] = [];
  const adapter = createDesktopPetRendererAdapter(
    {
      openWindow: async () => undefined,
      closeWindow: async () => undefined,
      publishSurfaceState: async (state) => {
        if (state.active) resolveActive(state);
      },
      listenWindowReady: async () => () => undefined,
      listenOverlayStatus: async (handler) => {
        status = handler;
        return () => undefined;
      },
      listenWindowClosed: async () => () => undefined,
      listenWindowClosedIdentity: async (handler) => {
        closed = handler;
        return () => undefined;
      },
    },
    { onRuntimeLost: (detail) => lost.push(detail) },
  );
  const start = adapter.start(
    DESKTOP_PET_PAYLOAD,
    operationContext(DESKTOP_PET_PAYLOAD, 21),
  );
  const activeIdentity = await activePublished;
  const closeHandler = closed as
    | ((identity: Live2dSurfaceRuntimeIdentity | null) => void)
    | null;
  const statusHandler = status as
    | ((value: Live2dOverlayRuntimeStatus) => void)
    | null;
  closeHandler?.(null);
  closeHandler?.({
    sessionOwner: activeIdentity.sessionOwner,
    generation: activeIdentity.generation - 1,
  });
  statusHandler?.({
    status: "ready",
    sessionOwner: activeIdentity.sessionOwner,
    generation: activeIdentity.generation,
  });
  await start;
  assert.equal(lost.length, 0);
  await adapter.stop(
    operationContext(DESKTOP_PET_PAYLOAD, activeIdentity.generation + 1),
  );
});

test("a stale Live2D close cannot reject a newer first-frame waiter", async () => {
  let status: ((value: Live2dOverlayRuntimeStatus) => void) | null = null;
  let closed: ((identity: Live2dSurfaceRuntimeIdentity | null) => void) | null =
    null;
  let applied: Live2dSettings | null = null;
  let markApplied: (() => void) | undefined;
  const appliedWindow = new Promise<void>((resolve) => { markApplied = resolve; });
  const lost: AiAvatarRuntimeLostDetail[] = [];
  const adapter = createLive2dRendererAdapter(
    () => managedSettings,
    {
      applyWindow: async (settings) => {
        applied = settings;
        markApplied?.();
      },
      closeWindow: async () => undefined,
      listenOverlayStatus: async (handler) => {
        status = handler;
        return () => undefined;
      },
      listenWindowClosed: async () => () => undefined,
      listenWindowClosedIdentity: async (handler) => {
        closed = handler;
        return () => undefined;
      },
    },
    { ...managedRuntime, onRuntimeLost: (detail) => lost.push(detail) },
  );
  const start = adapter.start(
    LIVE2D_PAYLOAD,
    operationContext(LIVE2D_PAYLOAD, 31),
  );
  await appliedWindow;
  const appliedSettings = applied as Live2dSettings | null;
  const closeHandler = closed as
    | ((identity: Live2dSurfaceRuntimeIdentity | null) => void)
    | null;
  const statusHandler = status as
    | ((value: Live2dOverlayRuntimeStatus) => void)
    | null;
  if (
    appliedSettings === null ||
    appliedSettings.runtimeSessionOwner === null
  ) {
    throw new Error("test.live2d_identity_missing");
  }
  closeHandler?.(null);
  closeHandler?.({
    sessionOwner: appliedSettings.runtimeSessionOwner,
    generation: appliedSettings.runtimeGeneration - 1,
  });
  statusHandler?.({
    status: "ready",
    sessionOwner: appliedSettings.runtimeSessionOwner,
    generation: appliedSettings.runtimeGeneration,
  });
  await start;
  assert.equal(lost.length, 0);
  await adapter.stop(
    operationContext(LIVE2D_PAYLOAD, appliedSettings.runtimeGeneration + 1),
  );
});

test("desktop-pet adapter reports only the active failed or closed identity", async () => {
  const observed: {
    ready: (() => void) | null;
    status: ((status: Live2dOverlayRuntimeStatus) => void) | null;
    closed: (() => void) | null;
    closedIdentity:
      | ((identity: Live2dSurfaceRuntimeIdentity | null) => void)
      | null;
    identity: Readonly<{ sessionOwner: string; generation: number }> | null;
  } = {
    ready: null,
    status: null,
    closed: null,
    closedIdentity: null,
    identity: null,
  };
  const lost: AiAvatarRuntimeLostDetail[] = [];
  const host: DesktopPetRendererHostPort = {
    openWindow: async () => undefined,
    closeWindow: async () => undefined,
    publishSurfaceState: async (state: DesktopPetSurfaceState) => {
      if (!state.active) return;
      observed.identity = {
        sessionOwner: state.sessionOwner,
        generation: state.generation,
      };
      observed.status?.({
        status: "ready",
        sessionOwner: state.sessionOwner,
        generation: state.generation,
      });
    },
    listenWindowReady: async (handler) => {
      observed.ready = handler;
      return () => undefined;
    },
    listenOverlayStatus: async (handler) => {
      observed.status = handler;
      return () => undefined;
    },
    listenWindowClosed: async (handler) => {
      observed.closed = handler;
      return () => undefined;
    },
    listenWindowClosedIdentity: async (handler) => {
      observed.closedIdentity = handler;
      return () => undefined;
    },
  };
  const adapter = createDesktopPetRendererAdapter(host, {
    onRuntimeLost: (detail) => lost.push(detail),
  });
  await adapter.start(
    DESKTOP_PET_PAYLOAD,
    operationContext(DESKTOP_PET_PAYLOAD, 1),
  );
  const active = observed.identity;
  if (active === null) throw new Error("test.active_identity_missing");

  observed.status?.({
    status: "failed",
    sessionOwner: "stale-owner",
    generation: active.generation,
    message: "stale-owner",
  });
  observed.status?.({
    status: "failed",
    sessionOwner: active.sessionOwner,
    generation: active.generation + 1,
    message: "stale-generation",
  });
  observed.closedIdentity?.({
    sessionOwner: active.sessionOwner,
    generation: active.generation + 1,
  });
  assert.equal(lost.length, 0);

  observed.closedIdentity?.(active);
  assert.equal(lost.length, 1);
  assert.equal(lost[0]?.mode, "desktop_pet");

  await adapter.update(
    DESKTOP_PET_PAYLOAD,
    operationContext(DESKTOP_PET_PAYLOAD, 2),
  );
  const updated = observed.identity;
  if (updated === null) throw new Error("test.updated_identity_missing");
  observed.status?.({
    status: "failed",
    sessionOwner: updated.sessionOwner,
    generation: updated.generation,
    message: "desktop_pet.surface_failed",
  });
  assert.equal(lost.length, 2);

  await adapter.stop(operationContext(DESKTOP_PET_PAYLOAD, 3));
  observed.closed?.();
  observed.closedIdentity?.(updated);
  assert.equal(lost.length, 2);
});

test("desktop-pet ready republish failure reports the current identity once", async () => {
  const listeners: {
    ready: (() => void) | null;
    status: ((status: Live2dOverlayRuntimeStatus) => void) | null;
  } = { ready: null, status: null };
  let rejectReadyRepublish = false;
  const lost: AiAvatarRuntimeLostDetail[] = [];
  const host: DesktopPetRendererHostPort = {
    openWindow: async () => undefined,
    closeWindow: async () => undefined,
    publishSurfaceState: async (state) => {
      if (rejectReadyRepublish) {
        throw new Error("desktop_pet.ready_republish_failed");
      }
      if (state.active) {
        listeners.status?.({
          status: "ready",
          sessionOwner: state.sessionOwner,
          generation: state.generation,
        });
      }
    },
    listenWindowReady: async (handler) => {
      listeners.ready = handler;
      return () => undefined;
    },
    listenOverlayStatus: async (handler) => {
      listeners.status = handler;
      return () => undefined;
    },
    listenWindowClosed: async () => () => undefined,
  };
  const adapter = createDesktopPetRendererAdapter(host, {
    onBackgroundError: () => undefined,
    onRuntimeLost: (detail) => lost.push(detail),
  });
  await adapter.start(
    DESKTOP_PET_PAYLOAD,
    operationContext(DESKTOP_PET_PAYLOAD, 3),
  );
  rejectReadyRepublish = true;
  listeners.ready?.();
  await new Promise<void>((resolve) => setTimeout(resolve, 0));
  assert.equal(lost.length, 1);
  assert.equal(lost[0]?.reason, "desktop_pet.ready_republish_failed");
});

test("Live2D adapter ignores stale and intentional close signals after ready", async () => {
  const observed: {
    status: ((status: Live2dOverlayRuntimeStatus) => void) | null;
    closed: (() => void) | null;
    closedIdentity:
      | ((identity: Live2dSurfaceRuntimeIdentity | null) => void)
      | null;
    settings: Live2dSettings | null;
  } = {
    status: null,
    closed: null,
    closedIdentity: null,
    settings: null,
  };
  const lost: AiAvatarRuntimeLostDetail[] = [];
  const host: Live2dRendererHostPort = {
    applyWindow: async (settings) => {
      observed.settings = settings;
      queueMicrotask(() => {
        const sessionOwner = settings.runtimeSessionOwner;
        if (sessionOwner === null) return;
        observed.status?.({
          status: "ready",
          sessionOwner,
          generation: settings.runtimeGeneration,
        });
      });
    },
    closeWindow: async () => {
      observed.closed?.();
    },
    listenOverlayStatus: async (handler) => {
      observed.status = handler;
      return () => undefined;
    },
    listenWindowClosed: async (handler) => {
      observed.closed = handler;
      return () => undefined;
    },
    listenWindowClosedIdentity: async (handler) => {
      observed.closedIdentity = handler;
      return () => undefined;
    },
  };
  const adapter = createLive2dRendererAdapter(
    () => managedSettings,
    host,
    { ...managedRuntime, onRuntimeLost: (detail) => lost.push(detail) },
  );
  await adapter.start(LIVE2D_PAYLOAD, operationContext(LIVE2D_PAYLOAD, 7));
  const applied = observed.settings;
  if (applied === null) throw new Error("test.live2d_settings_missing");
  const sessionOwner = applied.runtimeSessionOwner;
  if (sessionOwner === null) throw new Error("test.live2d_owner_missing");

  observed.status?.({
    status: "failed",
    sessionOwner,
    generation: 6,
    message: "stale",
  });
  observed.closedIdentity?.({
    sessionOwner,
    generation: 6,
  });
  assert.equal(lost.length, 0);

  observed.closedIdentity?.({
    sessionOwner,
    generation: 7,
  });
  assert.equal(lost.length, 1);

  await adapter.update(LIVE2D_PAYLOAD, operationContext(LIVE2D_PAYLOAD, 8));
  const updatedSettings = observed.settings;
  if (updatedSettings === null) {
    throw new Error("test.live2d_updated_settings_missing");
  }
  const updatedOwner = updatedSettings.runtimeSessionOwner;
  if (updatedOwner === null) {
    throw new Error("test.live2d_updated_owner_missing");
  }
  observed.status?.({
    status: "failed",
    sessionOwner: updatedOwner,
    generation: 8,
    message: "live2d.webgl_context_lost",
  });
  assert.equal(lost.length, 2);

  await adapter.stop(operationContext(LIVE2D_PAYLOAD, 9));
  observed.closedIdentity?.({
    sessionOwner: updatedOwner,
    generation: 8,
  });
  assert.equal(lost.length, 2);
});

test("Live2D runtime owns fatal WebGL loss and removes the listener before destroy", async () => {
  const source = await readFile(
    "apps/yichen-desktop-ui/src/modules/live2d/live2d-runtime.ts",
    "utf8",
  );
  assert.match(source, /addEventListener\("webglcontextlost"/);
  assert.match(source, /removeEventListener\(\s*"webglcontextlost"/);
  assert.match(source, /this\.removeCanvasListeners\?\.\(\);[\s\S]*this\.view\?\.dispose\(\);/);
  assert.match(source, /this\.view\.advance\(seconds\)/);
  assert.match(source, /this\.cancelFrame\(\);\s*this\.onFatalError/);
});
