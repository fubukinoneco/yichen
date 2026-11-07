import assert from "node:assert/strict";
import test from "node:test";

import {
  type AiAvatarCommitPayload,
  createVrm3dRendererAdapter,
  defaultAiAvatarSettings,
  resolveAiAvatarControlProfile,
  type Vrm3dRendererHostPort,
} from "../src/modules/ai-avatar/index.js";

function commitPayload(modelId = "vrm-default-open"): AiAvatarCommitPayload {
  const settings = {
    ...defaultAiAvatarSettings,
    enabled: true,
    selectedMode: "vrm3d" as const,
    modeSettings: {
      ...defaultAiAvatarSettings.modeSettings,
      vrm3d: {
        ...defaultAiAvatarSettings.modeSettings.vrm3d,
        modelId,
      },
    },
  };
  return {
    schemaVersion: 1,
    personId: "test-person",
    settings,
    runtime: {
      effectiveMode: "vrm3d",
      backend: {
        requestedBackend: "cpu",
        effectiveBackend: "cpu",
        supportsHardwareGpu: true,
        fallbackReason: null,
      },
    },
  };
}

function operationContext(generation = 1) {
  const lifetime = new AbortController();
  const operation = new AbortController();
  return {
    generation,
    runtime: {
      effectiveMode: "vrm3d" as const,
      backend: {
        requestedBackend: "cpu" as const,
        effectiveBackend: "cpu" as const,
        supportsHardwareGpu: true,
        fallbackReason: null,
      },
    },
    lifetimeSignal: lifetime.signal,
    operationSignal: operation.signal,
    isCurrent: () => true,
  };
}

test("VRM health monitor bounds a hung status request and fails closed", async () => {
  let statusCalls = 0;
  let forceStops = 0;
  let bubbleCloses = 0;
  const lost: Array<
    Readonly<{
      generation: number;
      sessionOwner: string;
      modelId: string | null;
    }>
  > = [];
  const never = new Promise<never>(() => undefined);
  const host: Vrm3dRendererHostPort = {
    start: async (request) => ({
      sessionOwner: request.sessionOwner,
      modelId: request.modelId,
      processId: 42,
      backend: request.backend,
      adapterName: "test-adapter",
      adapterType: request.backend === "cpu" ? "Cpu" : "DiscreteGpu",
      adapterBackend: "Dx12",
      firstFrameWidth: 64,
      firstFrameHeight: 64,
      firstFrameNontransparentPixels: 12,
      controlProfile: "vrm3d.standard",
      fixedMouthExpression: "aa",
      supportedExtensions: ["VRMC_vrm"],
      ignoredExtensions: [],
    }),
    stop: async () => ({ stopped: true, forced: false, exitCode: 0 }),
    forceStop: async () => {
      forceStops += 1;
      return { stopped: true, forced: true, exitCode: null };
    },
    action: async () => undefined,
    mouth: async () => undefined,
    status: () => {
      statusCalls += 1;
      return never;
    },
    closeBubbles: async () => {
      bubbleCloses += 1;
    },
  };
  const adapter = createVrm3dRendererAdapter(host, {
    healthPollIntervalMs: 5,
    healthPollTimeoutMs: 5,
    onRuntimeLost: (detail) => lost.push(detail),
  });
  const payload = commitPayload();
  await adapter.start(payload, operationContext());
  assert.equal(
    resolveAiAvatarControlProfile(payload.settings),
    "vrm3d.standard",
  );

  const lossDeadline = Date.now() + 500;
  while (lost.length === 0 && Date.now() < lossDeadline) {
    await new Promise<void>((resolve) => setTimeout(resolve, 5));
  }

  assert.equal(statusCalls, 1, "a hung native invoke must never overlap");
  assert.deepEqual(lost, [
    {
      generation: 1,
      sessionOwner: "vrm3d:1",
      modelId: "vrm-default-open",
    },
  ]);
  assert.equal(forceStops, 1);
  assert.equal(
    bubbleCloses,
    0,
    "the coordinator owns bubble cleanup so a stale crash callback cannot close a new mode",
  );
  assert.equal(resolveAiAvatarControlProfile(payload.settings), "vrm3d.none");

  await new Promise<void>((resolve) => setTimeout(resolve, 30));
  assert.equal(statusCalls, 1, "lost sessions must not leave a polling timer");
});

test("a late status result from an old generation cannot close a new VRM", async () => {
  type TestRuntimeStatus = {
    active: boolean;
    ready: boolean;
    sessionOwner: string | null;
    modelId: string | null;
    backend: "cpu" | "gpu" | null;
    processId: number | null;
  };
  let resolveOldStatus = (_status: TestRuntimeStatus): void => {
    throw new Error("old status resolver was not initialized");
  };
  const oldStatus = new Promise<TestRuntimeStatus>((resolve) => {
    resolveOldStatus = resolve;
  });
  let statusCalls = 0;
  const lost: number[] = [];
  const host: Vrm3dRendererHostPort = {
    start: async (request) => ({
      sessionOwner: request.sessionOwner,
      modelId: request.modelId,
      processId: request.sessionOwner.endsWith(":1") ? 41 : 42,
      backend: request.backend,
      adapterName: "test-adapter",
      adapterType: "Cpu",
      adapterBackend: "Dx12",
      firstFrameWidth: 64,
      firstFrameHeight: 64,
      firstFrameNontransparentPixels: 12,
      controlProfile: "vrm3d.standard",
      fixedMouthExpression: "aa",
      supportedExtensions: ["VRMC_vrm"],
      ignoredExtensions: [],
    }),
    stop: async () => ({ stopped: true, forced: false, exitCode: 0 }),
    forceStop: async () => ({ stopped: true, forced: true, exitCode: null }),
    action: async () => undefined,
    mouth: async () => undefined,
    status: () => {
      statusCalls += 1;
      if (statusCalls === 1) return oldStatus;
      return Promise.resolve({
        active: true,
        ready: true,
        sessionOwner: "vrm3d:2",
        modelId: "vrm-default-open",
        backend: "cpu",
        processId: 42,
      });
    },
    closeBubbles: async () => undefined,
  };
  const adapter = createVrm3dRendererAdapter(host, {
    healthPollIntervalMs: 5,
    healthPollTimeoutMs: 20,
    onRuntimeLost: (detail) => lost.push(detail.generation),
  });
  const payload = commitPayload();
  await adapter.start(payload, operationContext(1));
  await new Promise<void>((resolve) => setTimeout(resolve, 8));
  assert.equal(statusCalls, 1);
  await adapter.stop(operationContext(1));
  await adapter.start(payload, operationContext(2));
  await new Promise<void>((resolve) => setTimeout(resolve, 8));
  assert.equal(
    statusCalls,
    1,
    "new generation must join rather than overlap the stale native invoke",
  );
  resolveOldStatus({
    active: false,
    ready: false,
    sessionOwner: "vrm3d:1",
    modelId: "vrm-default-open",
    backend: "cpu",
    processId: 41,
  });
  await new Promise<void>((resolve) => setTimeout(resolve, 35));

  assert.deepEqual(lost, []);
  assert.ok(
    statusCalls >= 2,
    "monitor should resume with a fresh status request",
  );
  assert.equal(
    resolveAiAvatarControlProfile(payload.settings),
    "vrm3d.standard",
  );
  await adapter.stop(operationContext(2));
  assert.equal(resolveAiAvatarControlProfile(payload.settings), "vrm3d.none");
});
