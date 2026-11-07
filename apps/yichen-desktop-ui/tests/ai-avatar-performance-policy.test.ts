import assert from "node:assert/strict";
import test from "node:test";

import {
  planAiAvatarRuntimeTransition,
  resolveAiAvatarFramePolicy,
  shouldRenderAiAvatarFrame,
} from "../src/modules/ai-avatar/index.js";

const GPU_LIVE2D = {
  effectiveMode: "live2d" as const,
  backend: {
    requestedBackend: "gpu" as const,
    effectiveBackend: "gpu" as const,
    supportsHardwareGpu: true,
    fallbackReason: null,
  },
};

test("occluded and minimized renderers fully pause", () => {
  for (const state of ["occluded", "minimized"] as const) {
    const policy = resolveAiAvatarFramePolicy(GPU_LIVE2D, "high", state);
    assert.equal(policy.pauseRenderer, true);
    assert.equal(policy.targetFps, 0);
    assert.equal(policy.frameIntervalMs, null);
    assert.equal(shouldRenderAiAvatarFrame(null, 100, policy), false);
  }
});

test("Live2D GPU budgets are explicit and idle rendering is throttled", () => {
  const active = resolveAiAvatarFramePolicy(GPU_LIVE2D, "balanced", "active");
  const idle = resolveAiAvatarFramePolicy(GPU_LIVE2D, "balanced", "idle");
  assert.equal(active.targetFps, 30);
  assert.equal(idle.targetFps, 15);
  assert.equal(active.maxCachedModels, 1);
  assert.equal(active.maxResidentModelBytes, 256 * 1024 * 1024);
  assert.equal(shouldRenderAiAvatarFrame(null, 0, active), true);
  assert.equal(shouldRenderAiAvatarFrame(0, 10, active), false);
  assert.equal(shouldRenderAiAvatarFrame(0, 34, active), true);
  assert.equal(shouldRenderAiAvatarFrame(100, 90, active), true);
});

test("performance policy rejects backends that the mode does not implement", () => {
  assert.throws(
    () =>
      resolveAiAvatarFramePolicy(
        {
          effectiveMode: "live2d",
          backend: {
            requestedBackend: "cpu",
            effectiveBackend: "cpu",
            supportsHardwareGpu: true,
            fallbackReason: null,
          },
        },
        "low",
        "active",
      ),
    /ai_avatar\.performance_backend_unsupported/u,
  );
  assert.throws(
    () =>
      resolveAiAvatarFramePolicy(
        {
          effectiveMode: "desktop_pet",
          backend: {
            requestedBackend: "gpu",
            effectiveBackend: "gpu",
            supportsHardwareGpu: false,
            fallbackReason: null,
          },
        },
        "low",
        "active",
      ),
    /ai_avatar\.performance_backend_unsupported/u,
  );
});

test("desktop pet uses the explicit CPU budget without a fake GPU fallback", () => {
  const policy = resolveAiAvatarFramePolicy(
    {
      effectiveMode: "desktop_pet",
      backend: {
        requestedBackend: "cpu",
        effectiveBackend: "cpu",
        supportsHardwareGpu: false,
        fallbackReason: null,
      },
    },
    "high",
    "active",
  );
  assert.equal(policy.targetFps, 20);
  assert.equal(policy.maxResidentModelBytes, 96 * 1024 * 1024);
});

test("VRM frame targets match the native CPU and GPU renderer presets", () => {
  const cpu = resolveAiAvatarFramePolicy(
    {
      effectiveMode: "vrm3d",
      backend: {
        requestedBackend: "cpu",
        effectiveBackend: "cpu",
        supportsHardwareGpu: true,
        fallbackReason: null,
      },
    },
    "high",
    "active",
  );
  const gpu = resolveAiAvatarFramePolicy(
    {
      effectiveMode: "vrm3d",
      backend: {
        requestedBackend: "gpu",
        effectiveBackend: "gpu",
        supportsHardwareGpu: true,
        fallbackReason: null,
      },
    },
    "high",
    "active",
  );

  assert.equal(cpu.targetFps, 16);
  assert.equal(gpu.targetFps, 45);
});

test("mode switches release the old model before starting the new renderer", () => {
  assert.deepEqual(
    planAiAvatarRuntimeTransition(
      { runtime: GPU_LIVE2D, rendererRevision: "hiyori:v1" },
      {
        runtime: {
          effectiveMode: "vrm3d",
          backend: {
            requestedBackend: "gpu",
            effectiveBackend: "gpu",
            supportsHardwareGpu: true,
            fallbackReason: null,
          },
        },
        rendererRevision: "sample-vrm:v1",
      },
    ),
    [
      "stop_previous_renderer",
      "release_previous_model",
      "apply_shared_bubbles",
      "start_selected_renderer",
    ],
  );
  assert.deepEqual(
    planAiAvatarRuntimeTransition(
      { runtime: GPU_LIVE2D, rendererRevision: "hiyori:v1" },
      { runtime: GPU_LIVE2D, rendererRevision: "hiyori:v1" },
    ),
    ["apply_shared_bubbles", "update_renderer_settings"],
  );
  assert.deepEqual(
    planAiAvatarRuntimeTransition(
      { runtime: GPU_LIVE2D, rendererRevision: "hiyori:v1" },
      { runtime: GPU_LIVE2D, rendererRevision: "custom:v2" },
    ),
    [
      "stop_previous_renderer",
      "release_previous_model",
      "apply_shared_bubbles",
      "start_selected_renderer",
    ],
  );
  assert.deepEqual(
    planAiAvatarRuntimeTransition(
      { runtime: GPU_LIVE2D, rendererRevision: "hiyori:v1" },
      {
        runtime: { effectiveMode: "off", backend: null },
        rendererRevision: "off",
      },
    ),
    [
      "stop_previous_renderer",
      "release_previous_model",
      "close_shared_bubbles",
    ],
  );
});
