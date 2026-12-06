import {
  AI_AVATAR_SETTINGS_SCHEMA_VERSION,
  type AiAvatarBubbleFontStyle,
  type AiAvatarBubbleGeometry,
  type AiAvatarBubbleSettings,
  type AiAvatarCommitPayload,
  type AiAvatarDesktopPetSettings,
  type AiAvatarLive2dSettings,
  type AiAvatarMode,
  type AiAvatarModeSettings,
  type AiAvatarQuality,
  type AiAvatarSettings,
  type AiAvatarVrm3dSettings,
} from "./contracts.js";
import {
  assertAiAvatarRuntimeAvailable,
  resolveAiAvatarRuntimeAvailability,
  resolveAiAvatarRuntimeSelection,
} from "./mode-capabilities.js";

export const AI_AVATAR_SETTINGS_STORAGE_PREFIX = "yichen.ai-avatar.settings.v1";
export const AI_AVATAR_SETTINGS_EVENT = "yichen:ai-avatar-settings";

const LEGACY_LIVE2D_STORAGE_PREFIX = "yichen.live2d.settings.v10";
const EARLIER_LIVE2D_STORAGE_PREFIX = "yichen.live2d.settings.v9";
const MODES: readonly AiAvatarMode[] = ["live2d", "vrm3d", "desktopPet"];
const QUALITIES: readonly AiAvatarQuality[] = ["low", "balanced", "high"];
const BUBBLE_FONT_STYLES: readonly AiAvatarBubbleFontStyle[] = [
  "system",
  "rounded",
  "serif",
  "monospace",
];

export type AiAvatarSettingsStorage = Pick<Storage, "getItem" | "setItem">;
export type AiAvatarSettingsEventDetail = AiAvatarCommitPayload;

const DEFAULT_BUBBLES: AiAvatarBubbleSettings = {
  replyGeometry: null,
  statusGeometry: null,
  fontSize: 14,
  fontStyle: "system",
  opacity: 0.92,
  borderColor: "#78c8ed",
  backgroundColor: "#f7fbff",
  durationMs: 120_000,
};

const DEFAULT_LIVE2D_SETTINGS: AiAvatarLive2dSettings = {
  modelId: "hiyori",
  // The shipped renderer is the fixed Pixi/WebGL path.
  useGpu: true,
  quality: "low",
  scale: 1,
  idleMotion: true,
  pointerTracking: false,
  replyMotion: true,
  fixedMouthAnimation: true,
};

const DEFAULT_VRM3D_SETTINGS: AiAvatarVrm3dSettings = {
  modelId: "vrm1-constraint-twist-sample",
  useGpu: false,
  quality: "low",
  scale: 1,
  idleMotion: true,
  pointerTracking: false,
  springBones: false,
  fixedMouthAnimation: true,
};

const DEFAULT_DESKTOP_PET_SETTINGS: AiAvatarDesktopPetSettings = {
  modelId: "xiaochen",
  useGpu: false,
  scale: 1,
  roamDesktop: true,
  climbWindows: true,
  mouseGrab: true,
  throwOnRelease: true,
  randomActions: true,
  fixedMouthAnimation: true,
};

export const defaultAiAvatarSettings: AiAvatarSettings = {
  schemaVersion: AI_AVATAR_SETTINGS_SCHEMA_VERSION,
  enabled: false,
  selectedMode: "live2d",
  alwaysOnTop: true,
  bubbles: DEFAULT_BUBBLES,
  modeSettings: {
    live2d: DEFAULT_LIVE2D_SETTINGS,
    vrm3d: DEFAULT_VRM3D_SETTINGS,
    desktopPet: DEFAULT_DESKTOP_PET_SETTINGS,
  },
};

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function explicitUnsupportedSelectedBackendReason(
  value: unknown,
): "mode_cpu_unsupported" | "mode_gpu_unsupported" | null {
  if (!isRecord(value)) return null;
  const modeSettings = isRecord(value.modeSettings) ? value.modeSettings : {};
  if (value.selectedMode === "live2d") {
    const live2d = isRecord(modeSettings.live2d) ? modeSettings.live2d : {};
    return live2d.useGpu === false ? "mode_cpu_unsupported" : null;
  }
  if (value.selectedMode === "desktopPet") {
    const desktopPet = isRecord(modeSettings.desktopPet)
      ? modeSettings.desktopPet
      : {};
    return desktopPet.useGpu === true ? "mode_gpu_unsupported" : null;
  }
  return null;
}

export function assertAiAvatarSettingsDraftBackendSupported(
  value: unknown,
): void {
  const reason = explicitUnsupportedSelectedBackendReason(value);
  if (reason !== null) throw new Error(`ai_avatar.runtime_not_ready:${reason}`);
}

function booleanValue(value: unknown, fallback: boolean): boolean {
  return typeof value === "boolean" ? value : fallback;
}

function finiteNumber(value: unknown, fallback: number): number {
  return typeof value === "number" && Number.isFinite(value) ? value : fallback;
}

function clamp(value: number, minimum: number, maximum: number): number {
  return Math.max(minimum, Math.min(maximum, value));
}

function normalizeColor(value: unknown, fallback: string): string {
  return typeof value === "string" && /^#[0-9a-f]{6}$/i.test(value)
    ? value.toLowerCase()
    : fallback;
}

function normalizeModelId(value: unknown, fallback: string): string {
  if (typeof value !== "string") return fallback;
  const modelId = value.trim();
  return /^[a-z0-9][a-z0-9._-]{0,127}$/i.test(modelId) ? modelId : fallback;
}

function normalizeNullableModelId(
  value: unknown,
  fallback: string | null,
): string | null {
  if (value === null) return null;
  if (typeof value !== "string") return fallback;
  const modelId = value.trim();
  return /^[a-z0-9][a-z0-9._-]{0,127}$/i.test(modelId) ? modelId : fallback;
}

function normalizeQuality(
  value: unknown,
  fallback: AiAvatarQuality,
): AiAvatarQuality {
  return QUALITIES.includes(value as AiAvatarQuality)
    ? (value as AiAvatarQuality)
    : fallback;
}

export function normalizeAiAvatarBubbleGeometry(
  value: unknown,
): AiAvatarBubbleGeometry | null {
  if (!isRecord(value)) return null;
  const x = finiteNumber(value.x, Number.NaN);
  const y = finiteNumber(value.y, Number.NaN);
  const width = finiteNumber(value.width, Number.NaN);
  const height = finiteNumber(value.height, Number.NaN);
  if (![x, y, width, height].every(Number.isFinite)) return null;
  return {
    x: Math.round(clamp(x, -100_000, 100_000)),
    y: Math.round(clamp(y, -100_000, 100_000)),
    width: Math.round(clamp(width, 180, 2_400)),
    height: Math.round(clamp(height, 64, 1_600)),
  };
}

function normalizeBubbles(value: unknown): AiAvatarBubbleSettings {
  const source = isRecord(value) ? value : {};
  return {
    replyGeometry: normalizeAiAvatarBubbleGeometry(source.replyGeometry),
    statusGeometry: normalizeAiAvatarBubbleGeometry(source.statusGeometry),
    fontSize: clamp(
      finiteNumber(source.fontSize, DEFAULT_BUBBLES.fontSize),
      10,
      32,
    ),
    fontStyle: BUBBLE_FONT_STYLES.includes(
      source.fontStyle as AiAvatarBubbleFontStyle,
    )
      ? (source.fontStyle as AiAvatarBubbleFontStyle)
      : DEFAULT_BUBBLES.fontStyle,
    opacity: clamp(
      finiteNumber(source.opacity, DEFAULT_BUBBLES.opacity),
      0.2,
      1,
    ),
    borderColor: normalizeColor(
      source.borderColor,
      DEFAULT_BUBBLES.borderColor,
    ),
    backgroundColor: normalizeColor(
      source.backgroundColor,
      DEFAULT_BUBBLES.backgroundColor,
    ),
    durationMs: Math.round(
      clamp(
        finiteNumber(source.durationMs, DEFAULT_BUBBLES.durationMs),
        120_000,
        3_600_000,
      ),
    ),
  };
}

function normalizeLive2dSettings(value: unknown): AiAvatarLive2dSettings {
  const source = isRecord(value) ? value : {};
  return {
    modelId: normalizeModelId(source.modelId, DEFAULT_LIVE2D_SETTINGS.modelId),
    // Live2D currently has one production renderer: Pixi/WebGL. This is a
    // renderer identity, not a user preference, so stale CPU placeholders are
    // repaired instead of leaving an uneditable invalid setting behind.
    useGpu: true,
    quality: normalizeQuality(source.quality, DEFAULT_LIVE2D_SETTINGS.quality),
    scale: clamp(
      finiteNumber(source.scale, DEFAULT_LIVE2D_SETTINGS.scale),
      0.5,
      4,
    ),
    idleMotion: booleanValue(
      source.idleMotion,
      DEFAULT_LIVE2D_SETTINGS.idleMotion,
    ),
    pointerTracking: booleanValue(
      source.pointerTracking,
      DEFAULT_LIVE2D_SETTINGS.pointerTracking,
    ),
    replyMotion: booleanValue(
      source.replyMotion,
      DEFAULT_LIVE2D_SETTINGS.replyMotion,
    ),
    fixedMouthAnimation: booleanValue(
      source.fixedMouthAnimation,
      DEFAULT_LIVE2D_SETTINGS.fixedMouthAnimation,
    ),
  };
}

function normalizeVrm3dSettings(value: unknown): AiAvatarVrm3dSettings {
  const source = isRecord(value) ? value : {};
  return {
    modelId: normalizeModelId(source.modelId, DEFAULT_VRM3D_SETTINGS.modelId),
    useGpu: booleanValue(source.useGpu, DEFAULT_VRM3D_SETTINGS.useGpu),
    quality: normalizeQuality(source.quality, DEFAULT_VRM3D_SETTINGS.quality),
    scale: clamp(
      finiteNumber(source.scale, DEFAULT_VRM3D_SETTINGS.scale),
      0.25,
      4,
    ),
    idleMotion: booleanValue(
      source.idleMotion,
      DEFAULT_VRM3D_SETTINGS.idleMotion,
    ),
    // The current bounded native runtime does not implement these extensions.
    // Stored legacy true values must not silently advertise ignored behavior.
    pointerTracking: false,
    springBones: false,
    fixedMouthAnimation: booleanValue(
      source.fixedMouthAnimation,
      DEFAULT_VRM3D_SETTINGS.fixedMouthAnimation,
    ),
  };
}

function normalizeDesktopPetSettings(
  value: unknown,
): AiAvatarDesktopPetSettings {
  const source = isRecord(value) ? value : {};
  return {
    modelId: normalizeNullableModelId(
      source.modelId,
      DEFAULT_DESKTOP_PET_SETTINGS.modelId,
    ),
    useGpu: false,
    scale: clamp(
      finiteNumber(source.scale, DEFAULT_DESKTOP_PET_SETTINGS.scale),
      0.5,
      2.25,
    ),
    roamDesktop: booleanValue(
      source.roamDesktop,
      DEFAULT_DESKTOP_PET_SETTINGS.roamDesktop,
    ),
    climbWindows: booleanValue(
      source.climbWindows,
      DEFAULT_DESKTOP_PET_SETTINGS.climbWindows,
    ),
    mouseGrab: booleanValue(
      source.mouseGrab,
      DEFAULT_DESKTOP_PET_SETTINGS.mouseGrab,
    ),
    throwOnRelease: booleanValue(
      source.throwOnRelease,
      DEFAULT_DESKTOP_PET_SETTINGS.throwOnRelease,
    ),
    randomActions: booleanValue(
      source.randomActions,
      DEFAULT_DESKTOP_PET_SETTINGS.randomActions,
    ),
    fixedMouthAnimation: booleanValue(
      source.fixedMouthAnimation,
      DEFAULT_DESKTOP_PET_SETTINGS.fixedMouthAnimation,
    ),
  };
}

function normalizeModeSettings(value: unknown): AiAvatarModeSettings {
  const source = isRecord(value) ? value : {};
  return {
    live2d: normalizeLive2dSettings(source.live2d),
    vrm3d: normalizeVrm3dSettings(source.vrm3d),
    desktopPet: normalizeDesktopPetSettings(source.desktopPet),
  };
}

function migrateLegacySelectedModeGpuPreference(
  source: Record<string, unknown>,
  selectedMode: AiAvatarMode,
  modeSettings: AiAvatarModeSettings,
): AiAvatarModeSettings {
  if (typeof source.useGpu !== "boolean") return modeSettings;
  const rawModeSettings = isRecord(source.modeSettings)
    ? source.modeSettings
    : {};
  const rawSelectedMode = isRecord(rawModeSettings[selectedMode])
    ? rawModeSettings[selectedMode]
    : {};
  if (Object.hasOwn(rawSelectedMode, "useGpu")) return modeSettings;

  if (selectedMode === "vrm3d") {
    return {
      ...modeSettings,
      vrm3d: { ...modeSettings.vrm3d, useGpu: source.useGpu },
    };
  }
  return modeSettings;
}

function normalizeAiAvatarSettingsUnchecked(value: unknown): AiAvatarSettings {
  const source = isRecord(value) ? value : {};
  const selectedMode = MODES.includes(source.selectedMode as AiAvatarMode)
    ? (source.selectedMode as AiAvatarMode)
    : defaultAiAvatarSettings.selectedMode;
  const modeSettings = migrateLegacySelectedModeGpuPreference(
    source,
    selectedMode,
    normalizeModeSettings(source.modeSettings),
  );
  return {
    schemaVersion: AI_AVATAR_SETTINGS_SCHEMA_VERSION,
    enabled: booleanValue(source.enabled, defaultAiAvatarSettings.enabled),
    selectedMode,
    alwaysOnTop: booleanValue(
      source.alwaysOnTop,
      defaultAiAvatarSettings.alwaysOnTop,
    ),
    bubbles: normalizeBubbles(source.bubbles),
    modeSettings,
  };
}

export function normalizeAiAvatarSettings(value: unknown): AiAvatarSettings {
  try {
    return normalizeAiAvatarSettingsUnchecked(value);
  } catch {
    return normalizeAiAvatarSettingsUnchecked(undefined);
  }
}

function migrateLegacyBubbles(source: Record<string, unknown>): unknown {
  return {
    replyGeometry: source.replyBubbleGeometry,
    statusGeometry: source.statusBubbleGeometry,
    fontSize: source.bubbleFontSize,
    fontStyle: source.bubbleFontStyle,
    opacity: source.bubbleOpacity,
    borderColor: source.bubbleBorderColor,
    backgroundColor: source.bubbleBackgroundColor,
    durationMs: source.bubbleDurationMs,
  };
}

export function migrateLegacyLive2dSettings(value: unknown): AiAvatarSettings {
  if (!isRecord(value)) return normalizeAiAvatarSettings(undefined);
  return normalizeAiAvatarSettings({
    enabled: value.enabled,
    selectedMode: "live2d",
    alwaysOnTop: value.alwaysOnTop,
    bubbles: migrateLegacyBubbles(value),
    modeSettings: {
      live2d: {
        modelId: value.modelId,
        // The legacy runtime is Pixi/WebGL. Preserve that truth during
        // migration instead of labeling it as the new CPU path.
        useGpu: true,
        quality: value.quality,
        scale: value.scale,
        idleMotion: value.idleMotion,
        pointerTracking: value.pointerTracking,
        replyMotion: value.replyMotion,
        fixedMouthAnimation: value.textLipSync,
      },
    },
  });
}

export function validateAiAvatarPersonId(personId: string): string {
  if (!/^[0-9a-f]{64}$/.test(personId)) {
    throw new Error("ai_avatar.person_id_invalid");
  }
  return personId;
}

export function aiAvatarSettingsStorageKey(personId: string): string {
  return `${AI_AVATAR_SETTINGS_STORAGE_PREFIX}:${encodeURIComponent(
    validateAiAvatarPersonId(personId),
  )}`;
}

export function legacyLive2dSettingsStorageKey(personId: string): string {
  return `${LEGACY_LIVE2D_STORAGE_PREFIX}:${encodeURIComponent(
    validateAiAvatarPersonId(personId),
  )}`;
}

function earlierLive2dSettingsStorageKey(personId: string): string {
  return `${EARLIER_LIVE2D_STORAGE_PREFIX}:${encodeURIComponent(
    validateAiAvatarPersonId(personId),
  )}`;
}

function browserStorage(): AiAvatarSettingsStorage | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch {
    return null;
  }
}

export function loadAiAvatarSettings(
  personId: string,
  storage: AiAvatarSettingsStorage | null = browserStorage(),
): AiAvatarSettings {
  const validatedPersonId = validateAiAvatarPersonId(personId);
  if (storage === null) return normalizeAiAvatarSettings(undefined);
  try {
    const current = storage.getItem(
      aiAvatarSettingsStorageKey(validatedPersonId),
    );
    if (current !== null) {
      const parsed = JSON.parse(current) as unknown;
      const unsupportedBackendReason =
        explicitUnsupportedSelectedBackendReason(parsed);
      const normalized = normalizeAiAvatarSettings(parsed);
      if (unsupportedBackendReason !== null) {
        const repaired = {
          ...normalized,
          enabled:
            isRecord(parsed) && parsed.enabled === true
              ? false
              : normalized.enabled,
        };
        try {
          storage.setItem(
            aiAvatarSettingsStorageKey(validatedPersonId),
            JSON.stringify(repaired),
          );
        } catch {
          // Runtime safety does not depend on repairing persistent storage.
        }
        return repaired;
      }
      const availability = resolveAiAvatarRuntimeAvailability(normalized);
      if (normalized.enabled && !availability.ready) {
        const disabled = { ...normalized, enabled: false };
        try {
          storage.setItem(
            aiAvatarSettingsStorageKey(validatedPersonId),
            JSON.stringify(disabled),
          );
        } catch {
          // Runtime safety does not depend on repairing persistent storage.
        }
        return disabled;
      }
      return normalized;
    }
    const legacy =
      storage.getItem(legacyLive2dSettingsStorageKey(validatedPersonId)) ??
      storage.getItem(earlierLive2dSettingsStorageKey(validatedPersonId));
    if (legacy === null) return normalizeAiAvatarSettings(undefined);
    const parsed = JSON.parse(legacy) as unknown;
    if (!isRecord(parsed)) return normalizeAiAvatarSettings(undefined);
    const migrated = migrateLegacyLive2dSettings(parsed);
    try {
      storage.setItem(
        aiAvatarSettingsStorageKey(validatedPersonId),
        JSON.stringify(migrated),
      );
    } catch {
      // A failed write is deliberately retried on the next load.
    }
    return migrated;
  } catch {
    return normalizeAiAvatarSettings(undefined);
  }
}

export function createAiAvatarSettingsDraft(
  committed: unknown,
): AiAvatarSettings {
  const normalized = normalizeAiAvatarSettings(committed);
  return explicitUnsupportedSelectedBackendReason(committed) === null
    ? normalized
    : { ...normalized, enabled: false };
}

export function hasAiAvatarSettingsChanges(
  draft: unknown,
  committed: unknown,
): boolean {
  return (
    JSON.stringify(normalizeAiAvatarSettings(draft)) !==
    JSON.stringify(normalizeAiAvatarSettings(committed))
  );
}

export function createAiAvatarCommitPayload(
  personId: string,
  draft: unknown,
): AiAvatarCommitPayload {
  assertAiAvatarSettingsDraftBackendSupported(draft);
  const settings = normalizeAiAvatarSettings(draft);
  return {
    schemaVersion: AI_AVATAR_SETTINGS_SCHEMA_VERSION,
    personId: validateAiAvatarPersonId(personId),
    settings,
    runtime: resolveAiAvatarRuntimeSelection(settings),
  };
}

export function saveAiAvatarSettings(
  personId: string,
  draft: unknown,
  storage: AiAvatarSettingsStorage | null = browserStorage(),
): AiAvatarCommitPayload {
  if (storage === null) throw new Error("ai_avatar.storage_unavailable");
  const payload = createAiAvatarCommitPayload(personId, draft);
  assertAiAvatarRuntimeAvailable(payload.settings);
  storage.setItem(
    aiAvatarSettingsStorageKey(payload.personId),
    JSON.stringify(payload.settings),
  );
  if (
    typeof CustomEvent !== "undefined" &&
    typeof globalThis.dispatchEvent === "function"
  ) {
    globalThis.dispatchEvent(
      new CustomEvent<AiAvatarSettingsEventDetail>(AI_AVATAR_SETTINGS_EVENT, {
        detail: payload,
      }),
    );
  }
  return payload;
}
