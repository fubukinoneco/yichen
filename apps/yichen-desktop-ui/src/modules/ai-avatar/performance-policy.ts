import type {
  AiAvatarEffectiveMode,
  AiAvatarQuality,
  AiAvatarRenderBackend,
  AiAvatarRuntimeSelection,
} from "./contracts.js";

export type AiAvatarVisibilityState =
  | "active"
  | "idle"
  | "occluded"
  | "minimized"
  | "battery_saver";

export type AiAvatarFramePolicy = Readonly<{
  targetFps: number;
  frameIntervalMs: number | null;
  pauseRenderer: boolean;
  maxResidentModelBytes: number;
  maxTextureDimension: number;
  maxCachedModels: 1;
}>;

const MIB = 1024 * 1024;

export const DESKTOP_PET_FRAME_RATES = {
  idle: 8,
  active: 12,
  interactive: 20,
} as const;

export type DesktopPetFrameRateTier = keyof typeof DESKTOP_PET_FRAME_RATES;

export function resolveDesktopPetFrameIntervalMs(
  tier: DesktopPetFrameRateTier,
): number {
  return 1000 / DESKTOP_PET_FRAME_RATES[tier];
}

const FPS_BY_MODE: Readonly<
  Record<
    Exclude<AiAvatarEffectiveMode, "off">,
    Readonly<
      Partial<
        Record<AiAvatarRenderBackend, Readonly<Record<AiAvatarQuality, number>>>
      >
    >
  >
> = {
  live2d: {
    gpu: { low: 20, balanced: 30, high: 45 },
  },
  vrm3d: {
    cpu: { low: 8, balanced: 12, high: 16 },
    gpu: { low: 20, balanced: 30, high: 45 },
  },
  desktop_pet: {
    cpu: {
      low: DESKTOP_PET_FRAME_RATES.idle,
      balanced: DESKTOP_PET_FRAME_RATES.active,
      high: DESKTOP_PET_FRAME_RATES.interactive,
    },
  },
};

const RESOURCE_BUDGETS: Readonly<
  Record<
    Exclude<AiAvatarEffectiveMode, "off">,
    Readonly<
      Partial<
        Record<
          AiAvatarRenderBackend,
          Readonly<{ bytes: number; textureDimension: number }>
        >
      >
    >
  >
> = {
  live2d: {
    gpu: { bytes: 256 * MIB, textureDimension: 8192 },
  },
  vrm3d: {
    cpu: { bytes: 384 * MIB, textureDimension: 4096 },
    gpu: { bytes: 768 * MIB, textureDimension: 8192 },
  },
  desktop_pet: {
    cpu: { bytes: 96 * MIB, textureDimension: 4096 },
  },
};

export function resolveAiAvatarFramePolicy(
  runtime: AiAvatarRuntimeSelection,
  quality: AiAvatarQuality,
  visibility: AiAvatarVisibilityState,
): AiAvatarFramePolicy {
  if (runtime.effectiveMode === "off" || runtime.backend === null) {
    return {
      targetFps: 0,
      frameIntervalMs: null,
      pauseRenderer: true,
      maxResidentModelBytes: 0,
      maxTextureDimension: 0,
      maxCachedModels: 1,
    };
  }

  const mode = runtime.effectiveMode;
  const backend = runtime.backend.effectiveBackend;
  const frameRates = FPS_BY_MODE[mode][backend];
  const budget = RESOURCE_BUDGETS[mode][backend];
  if (frameRates === undefined || budget === undefined) {
    throw new Error("ai_avatar.performance_backend_unsupported");
  }
  if (visibility === "occluded" || visibility === "minimized") {
    return {
      targetFps: 0,
      frameIntervalMs: null,
      pauseRenderer: true,
      maxResidentModelBytes: 0,
      maxTextureDimension: 0,
      maxCachedModels: 1,
    };
  }
  const baseFps = frameRates[quality];
  const targetFps =
    visibility === "idle"
      ? Math.max(4, Math.floor(baseFps / 2))
      : visibility === "battery_saver"
        ? Math.max(6, Math.floor(baseFps / 3))
        : baseFps;
  return {
    targetFps,
    frameIntervalMs: 1000 / targetFps,
    pauseRenderer: false,
    maxResidentModelBytes: budget.bytes,
    maxTextureDimension: budget.textureDimension,
    maxCachedModels: 1,
  };
}

export function shouldRenderAiAvatarFrame(
  lastFrameAtMs: number | null,
  nowMs: number,
  policy: AiAvatarFramePolicy,
): boolean {
  if (
    policy.pauseRenderer ||
    policy.frameIntervalMs === null ||
    !Number.isFinite(nowMs)
  ) {
    return false;
  }
  if (lastFrameAtMs === null || !Number.isFinite(lastFrameAtMs)) return true;
  const elapsedMs = nowMs - lastFrameAtMs;
  return elapsedMs < 0 || elapsedMs >= policy.frameIntervalMs;
}

export type AiAvatarRuntimeTransitionStep =
  | "stop_previous_renderer"
  | "release_previous_model"
  | "apply_shared_bubbles"
  | "close_shared_bubbles"
  | "update_renderer_settings"
  | "start_selected_renderer";

export type AiAvatarRuntimeIdentity = Readonly<{
  runtime: AiAvatarRuntimeSelection;
  rendererRevision: string;
}>;

/**
 * The renderer owner executes these in order and never keeps two character
 * renderers resident. The revision contains model identity and all settings
 * that require a renderer restart, so changing models cannot be mistaken for
 * an in-place update.
 */
export function planAiAvatarRuntimeTransition(
  previous: AiAvatarRuntimeIdentity,
  next: AiAvatarRuntimeIdentity,
): readonly AiAvatarRuntimeTransitionStep[] {
  const sameRuntime =
    previous.runtime.effectiveMode === next.runtime.effectiveMode &&
    previous.runtime.backend?.effectiveBackend ===
      next.runtime.backend?.effectiveBackend &&
    previous.rendererRevision === next.rendererRevision;
  if (sameRuntime) {
    return previous.runtime.effectiveMode === "off"
      ? ["close_shared_bubbles"]
      : ["apply_shared_bubbles", "update_renderer_settings"];
  }
  const steps: AiAvatarRuntimeTransitionStep[] = [];
  if (previous.runtime.effectiveMode !== "off") {
    steps.push("stop_previous_renderer", "release_previous_model");
  }
  if (next.runtime.effectiveMode === "off") {
    steps.push("close_shared_bubbles");
  } else {
    steps.push("apply_shared_bubbles");
    steps.push("start_selected_renderer");
  }
  return steps;
}
