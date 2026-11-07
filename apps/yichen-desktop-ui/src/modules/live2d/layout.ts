import { resolveAiAvatarFramePolicy } from "../ai-avatar/performance-policy.js";
import type { Live2dQuality } from "./contracts.js";

export const LIVE2D_BASE_VIEWPORT_WIDTH = 440;
export const LIVE2D_BASE_VIEWPORT_HEIGHT = 640;
export const LIVE2D_MIN_SCALE = 0.5;
export const LIVE2D_MAX_SCALE = 4;
export const LIVE2D_SCALE_STEP = 0.5;

export const LIVE2D_RENDER_PIXEL_BUDGET: Readonly<
  Record<Live2dQuality, number>
> = {
  low: 1_500_000,
  balanced: 2_500_000,
  high: 4_000_000,
};

const LIVE2D_GPU_RUNTIME = Object.freeze({
  effectiveMode: "live2d" as const,
  backend: Object.freeze({
    requestedBackend: "gpu" as const,
    effectiveBackend: "gpu" as const,
    supportsHardwareGpu: true,
    fallbackReason: null,
  }),
});

const LIVE2D_RENDER_MAX_RESOLUTION: Readonly<Record<Live2dQuality, number>> = {
  low: 1,
  balanced: 1.25,
  high: 2,
};

export function normalizeLive2dScale(value: number): number {
  const clamped = Math.max(LIVE2D_MIN_SCALE, Math.min(LIVE2D_MAX_SCALE, value));
  return Math.round(clamped / LIVE2D_SCALE_STEP) * LIVE2D_SCALE_STEP;
}

/**
 * The native window grows with the requested scale but is capped to its
 * monitor work area. Use the actual viewport so dialogue typography follows
 * the visible model instead of allocating an oversized render surface.
 */
export function effectiveLive2dViewportScale(
  requestedScale: number,
  viewportWidth: number,
  viewportHeight: number,
): number {
  const representedScale = representedLive2dViewportScale(
    viewportWidth,
    viewportHeight,
  );
  return Math.min(normalizeLive2dScale(requestedScale), representedScale);
}

/** Keeps browser fallback and native-window transitions from enlarging past the host. */
export function live2dModelFitMultiplier(
  requestedScale: number,
  viewportWidth: number,
  viewportHeight: number,
): number {
  const representedScale = representedLive2dViewportScale(
    viewportWidth,
    viewportHeight,
  );
  return (
    effectiveLive2dViewportScale(
      requestedScale,
      viewportWidth,
      viewportHeight,
    ) / representedScale
  );
}

/** Caps backing pixels independently from the user-visible model scale. */
export function live2dRenderProfile(
  quality: Live2dQuality,
  pixelRatio: number,
  viewportWidth: number,
  viewportHeight: number,
): Readonly<{ resolution: number; maxFps: number }> {
  const safePixelRatio =
    Number.isFinite(pixelRatio) && pixelRatio > 0 ? pixelRatio : 1;
  const width =
    Number.isFinite(viewportWidth) && viewportWidth > 0 ? viewportWidth : 1;
  const height =
    Number.isFinite(viewportHeight) && viewportHeight > 0 ? viewportHeight : 1;
  const budgetResolution = Math.sqrt(
    LIVE2D_RENDER_PIXEL_BUDGET[quality] / (width * height),
  );
  return {
    resolution: Math.max(
      0.5,
      Math.min(
        safePixelRatio,
        LIVE2D_RENDER_MAX_RESOLUTION[quality],
        budgetResolution,
      ),
    ),
    maxFps: resolveAiAvatarFramePolicy(LIVE2D_GPU_RUNTIME, quality, "active")
      .targetFps,
  };
}

function representedLive2dViewportScale(
  viewportWidth: number,
  viewportHeight: number,
): number {
  if (
    !Number.isFinite(viewportWidth) ||
    !Number.isFinite(viewportHeight) ||
    viewportWidth <= 0 ||
    viewportHeight <= 0
  ) {
    return LIVE2D_MIN_SCALE;
  }
  return Math.max(
    Number.EPSILON,
    Math.min(
      viewportWidth / LIVE2D_BASE_VIEWPORT_WIDTH,
      viewportHeight / LIVE2D_BASE_VIEWPORT_HEIGHT,
    ),
  );
}
