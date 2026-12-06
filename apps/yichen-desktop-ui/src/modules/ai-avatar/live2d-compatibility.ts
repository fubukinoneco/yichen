import type {
  Live2dBubbleLayout,
  Live2dSettings,
} from "../live2d/contracts.js";
import { managedAvatarPackageId } from "./model-library.js";
import {
  defaultLive2dSettings,
  live2dSettingsStorageKey,
  normalizeLive2dSettings,
  validateLive2dPersonId,
} from "../live2d/settings.js";
import {
  AI_AVATAR_SETTINGS_EVENT,
  type AiAvatarCommitPayload,
  type AiAvatarSettings,
  aiAvatarSettingsStorageKey,
  assertAiAvatarRuntimeAvailable,
  assertAiAvatarSettingsDraftBackendSupported,
  createAiAvatarCommitPayload,
  normalizeAiAvatarSettings,
  resolveAiAvatarRuntimeAvailability,
} from "./index.js";

export const LIVE2D_SETTINGS_EVENT = "yichen:live2d-settings" as const;
export const LIVE2D_SETTINGS_DRAFT_EVENT =
  "yichen:live2d-settings-draft" as const;

export type AiAvatarLive2dStorage = Pick<
  Storage,
  "getItem" | "setItem" | "removeItem"
>;

function resolveStorage(): AiAvatarLive2dStorage {
  return globalThis.localStorage;
}

function restoreStorageValue(
  storage: AiAvatarLive2dStorage,
  key: string,
  value: string | null,
): void {
  if (value === null) storage.removeItem(key);
  else storage.setItem(key, value);
}

export function mergeLive2dSettingsIntoAiAvatar(
  avatarValue: unknown,
  live2dValue: unknown,
): AiAvatarSettings {
  const avatar = normalizeAiAvatarSettings(avatarValue);
  const live2d = normalizeLive2dSettings(live2dValue);
  return normalizeAiAvatarSettings({
    ...avatar,
    bubbles: {
      replyGeometry: live2d.replyBubbleGeometry,
      statusGeometry: live2d.statusBubbleGeometry,
      fontSize: live2d.bubbleFontSize,
      fontStyle: live2d.bubbleFontStyle,
      opacity: live2d.bubbleOpacity,
      borderColor: live2d.bubbleBorderColor,
      backgroundColor: live2d.bubbleBackgroundColor,
      durationMs: live2d.bubbleDurationMs,
    },
    modeSettings: {
      ...avatar.modeSettings,
      live2d: {
        ...avatar.modeSettings.live2d,
        modelId: live2d.modelId,
        quality: live2d.quality,
        scale: live2d.scale,
        idleMotion: live2d.idleMotion,
        pointerTracking: live2d.pointerTracking,
        replyMotion: live2d.replyMotion,
        fixedMouthAnimation: live2d.textLipSync,
      },
    },
  });
}

export type Live2dSettingsDraftChange = Readonly<{
  personId: string;
  settings: Live2dSettings;
  changedKeys: readonly (keyof Live2dSettings)[];
}>;

export function publishLive2dSettingsDraft(
  personId: string,
  value: Partial<Live2dSettings>,
): Live2dSettingsDraftChange {
  const source =
    typeof value === "object" && value !== null
      ? (value as Record<string, unknown>)
      : {};
  const changedKeys = (
    Object.keys(defaultLive2dSettings) as (keyof Live2dSettings)[]
  ).filter((key) => Object.hasOwn(source, key));
  const change = {
    personId: validateLive2dPersonId(personId),
    settings: normalizeLive2dSettings({
      ...defaultLive2dSettings,
      ...value,
    }),
    changedKeys,
  };
  if (
    typeof CustomEvent !== "undefined" &&
    typeof globalThis.dispatchEvent === "function"
  ) {
    globalThis.dispatchEvent(
      new CustomEvent(LIVE2D_SETTINGS_DRAFT_EVENT, { detail: change }),
    );
  }
  return change;
}

export function deriveLive2dSettingsFromAiAvatar(
  avatarValue: unknown,
  live2dValue: unknown,
): Live2dSettings {
  const avatar = normalizeAiAvatarSettings(avatarValue);
  const live2d = normalizeLive2dSettings(live2dValue);
  const mode = avatar.modeSettings.live2d;
  const availability = resolveAiAvatarRuntimeAvailability(
    "live2d",
    avatar.modeSettings.live2d.useGpu,
  );
  return normalizeLive2dSettings({
    ...live2d,
    enabled:
      avatar.enabled && avatar.selectedMode === "live2d" && availability.ready &&
      managedAvatarPackageId(mode.modelId) !== null,
    alwaysOnTop: avatar.alwaysOnTop,
    modelId: mode.modelId,
    quality: mode.quality,
    scale: mode.scale,
    idleMotion: mode.idleMotion,
    pointerTracking: mode.pointerTracking,
    replyMotion: mode.replyMotion,
    textLipSync: mode.fixedMouthAnimation,
    replyBubbleGeometry: avatar.bubbles.replyGeometry,
    statusBubbleGeometry: avatar.bubbles.statusGeometry,
    bubbleFontSize: avatar.bubbles.fontSize,
    bubbleFontStyle: avatar.bubbles.fontStyle,
    bubbleOpacity: avatar.bubbles.opacity,
    bubbleBorderColor: avatar.bubbles.borderColor,
    bubbleBackgroundColor: avatar.bubbles.backgroundColor,
    bubbleDurationMs: avatar.bubbles.durationMs,
  });
}

export async function publishLive2dBubbleLayoutDraftAndRestore(
  personId: string,
  layout: Live2dBubbleLayout,
  committedAvatarValue: unknown,
  committedLive2dValue: unknown,
  restore: (settings: Live2dSettings) => Promise<unknown>,
): Promise<Live2dSettings> {
  publishLive2dSettingsDraft(personId, {
    replyBubbleGeometry: layout.reply,
    statusBubbleGeometry: layout.status,
  });
  const committed = deriveLive2dSettingsFromAiAvatar(
    committedAvatarValue,
    committedLive2dValue,
  );
  await restore(committed);
  return committed;
}

export function shouldDisableAiAvatarOnLive2dClose(
  avatarValue: unknown,
): boolean {
  const avatar = normalizeAiAvatarSettings(avatarValue);
  return avatar.enabled && avatar.selectedMode === "live2d";
}

export function commitAiAvatarAndLive2dSettings(
  personId: string,
  avatarDraft: unknown,
  live2dDraft: unknown,
  storage: AiAvatarLive2dStorage = resolveStorage(),
  settingsAuthority: "avatar" | "live2d" = "live2d",
): Readonly<{
  payload: AiAvatarCommitPayload;
  live2dSettings: Live2dSettings;
}> {
  assertAiAvatarSettingsDraftBackendSupported(avatarDraft);
  const normalizedLive2d = normalizeLive2dSettings(live2dDraft);
  // A switch-only commit must not round-trip canonical preferences through
  // the legacy renderer's quantized compatibility projection.
  const settings = settingsAuthority === "avatar"
    ? normalizeAiAvatarSettings(avatarDraft)
    : mergeLive2dSettingsIntoAiAvatar(avatarDraft, normalizedLive2d);
  assertAiAvatarRuntimeAvailable(settings);

  const payload = createAiAvatarCommitPayload(personId, settings);
  const live2dSettings = deriveLive2dSettingsFromAiAvatar(
    settings,
    normalizedLive2d,
  );
  const avatarKey = aiAvatarSettingsStorageKey(payload.personId);
  const live2dKey = live2dSettingsStorageKey(payload.personId);
  const previousAvatar = storage.getItem(avatarKey);
  const previousLive2d = storage.getItem(live2dKey);

  try {
    storage.setItem(live2dKey, JSON.stringify(live2dSettings));
    storage.setItem(avatarKey, JSON.stringify(payload.settings));
  } catch (error) {
    try {
      restoreStorageValue(storage, avatarKey, previousAvatar);
      restoreStorageValue(storage, live2dKey, previousLive2d);
    } catch (rollbackError) {
      throw new AggregateError(
        [error, rollbackError],
        "ai_avatar.compatibility_rollback_failed",
      );
    }
    throw error;
  }

  if (
    typeof CustomEvent !== "undefined" &&
    typeof globalThis.dispatchEvent === "function"
  ) {
    globalThis.dispatchEvent(
      new CustomEvent(AI_AVATAR_SETTINGS_EVENT, { detail: payload }),
    );
    globalThis.dispatchEvent(
      new CustomEvent(LIVE2D_SETTINGS_EVENT, {
        detail: { personId: payload.personId, settings: live2dSettings },
      }),
    );
  }

  return { payload, live2dSettings };
}
