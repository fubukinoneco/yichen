import type {
  AiAvatarBackendResolution,
  AiAvatarMode,
  AiAvatarModeCapability,
  AiAvatarRenderBackend,
  AiAvatarRuntimeAvailability,
  AiAvatarRuntimeSelection,
  AiAvatarSettings,
} from "./contracts.js";
import { managedAvatarPackageId } from "./model-library.js";

export const AI_AVATAR_MODE_CAPABILITIES: Readonly<
  Record<AiAvatarMode, AiAvatarModeCapability>
> = {
  live2d: {
    mode: "live2d",
    supportsCpu: false,
    supportsGpu: true,
  },
  vrm3d: {
    mode: "vrm3d",
    supportsCpu: true,
    supportsGpu: true,
  },
  desktopPet: {
    mode: "desktopPet",
    supportsCpu: true,
    supportsGpu: false,
  },
};

const CURRENT_RUNTIME_AVAILABILITY: Readonly<
  Record<AiAvatarMode, Readonly<Record<AiAvatarRenderBackend, boolean>>>
> = {
  live2d: { cpu: false, gpu: true },
  vrm3d: { cpu: true, gpu: true },
  desktopPet: { cpu: true, gpu: false },
};

export function resolveAiAvatarBackend(
  mode: AiAvatarMode,
  useGpu: boolean,
): AiAvatarBackendResolution {
  const capability = AI_AVATAR_MODE_CAPABILITIES[mode];
  const requestedBackend: AiAvatarRenderBackend = useGpu ? "gpu" : "cpu";
  if (!useGpu && !capability.supportsCpu) {
    throw new Error("ai_avatar.runtime_not_ready:mode_cpu_unsupported");
  }
  if (useGpu && !capability.supportsGpu) {
    throw new Error("ai_avatar.runtime_not_ready:mode_gpu_unsupported");
  }
  return {
    requestedBackend,
    effectiveBackend: requestedBackend,
    supportsHardwareGpu: capability.supportsGpu,
    fallbackReason: null,
  };
}

type AiAvatarGpuPreferenceSettings = Pick<
  AiAvatarSettings,
  "selectedMode" | "modeSettings"
>;

export function resolveAiAvatarSelectedUseGpu(
  settings: AiAvatarGpuPreferenceSettings,
): boolean {
  if (settings.selectedMode === "live2d") return true;
  if (settings.selectedMode === "desktopPet") return false;
  return settings.modeSettings.vrm3d.useGpu === true;
}

export function resolveAiAvatarRuntimeSelection(
  settings: Pick<AiAvatarSettings, "enabled" | "selectedMode" | "modeSettings">,
): AiAvatarRuntimeSelection {
  const enabled = settings.enabled;
  const selectedMode = settings.selectedMode;
  const useGpu = resolveAiAvatarSelectedUseGpu(settings);
  if (!enabled || (selectedMode === "live2d" && managedAvatarPackageId(settings.modeSettings.live2d.modelId) === null)) {
    return { effectiveMode: "off", backend: null };
  }
  return {
    effectiveMode: selectedMode === "desktopPet" ? "desktop_pet" : selectedMode,
    backend: resolveAiAvatarBackend(selectedMode, useGpu),
  };
}

export function resolveAiAvatarRuntimeAvailability(
  settings: AiAvatarGpuPreferenceSettings,
): AiAvatarRuntimeAvailability;
export function resolveAiAvatarRuntimeAvailability(
  mode: AiAvatarMode,
  useGpu: boolean,
): AiAvatarRuntimeAvailability;
export function resolveAiAvatarRuntimeAvailability(
  settingsOrMode: AiAvatarGpuPreferenceSettings | AiAvatarMode,
  explicitUseGpu?: boolean,
): AiAvatarRuntimeAvailability {
  const mode =
    typeof settingsOrMode === "string"
      ? settingsOrMode
      : settingsOrMode.selectedMode;
  const useGpu =
    typeof settingsOrMode === "string"
      ? explicitUseGpu === true
      : resolveAiAvatarSelectedUseGpu(settingsOrMode);
  if (!useGpu && !AI_AVATAR_MODE_CAPABILITIES[mode].supportsCpu) {
    return { ready: false, reason: "mode_cpu_unsupported" };
  }
  if (useGpu && !AI_AVATAR_MODE_CAPABILITIES[mode].supportsGpu) {
    return { ready: false, reason: "mode_gpu_unsupported" };
  }
  const backend = resolveAiAvatarBackend(mode, useGpu).effectiveBackend;
  if (CURRENT_RUNTIME_AVAILABILITY[mode][backend]) {
    return { ready: true, reason: null };
  }
  return {
    ready: false,
    reason:
      mode === "live2d"
        ? "live2d_renderer_pending"
        : mode === "vrm3d"
          ? "vrm3d_renderer_pending"
          : "desktop_pet_renderer_pending",
  };
}

/**
 * Settings may describe a future backend, but a committed selection must
 * always be runnable now. This prevents a disabled placeholder configuration
 * from later being mistaken for an available renderer.
 */
export function assertAiAvatarRuntimeAvailable(
  settings: AiAvatarGpuPreferenceSettings & Partial<Pick<AiAvatarSettings, "enabled">>,
): void {
  if (settings.enabled && settings.selectedMode === "live2d" && managedAvatarPackageId(settings.modeSettings.live2d.modelId) === null) {
    throw new Error("live2d.model_selection_required");
  }
  const availability = resolveAiAvatarRuntimeAvailability(settings);
  if (!availability.ready) {
    throw new Error(
      `ai_avatar.runtime_not_ready:${availability.reason ?? "unknown"}`,
    );
  }
}
