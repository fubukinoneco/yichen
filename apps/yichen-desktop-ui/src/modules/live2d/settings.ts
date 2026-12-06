import type {
  Live2dActivityBinding,
  Live2dActivityBindings,
  Live2dActivityCue,
  Live2dBubbleFontStyle,
  Live2dBubbleGeometry,
  Live2dExpression,
  Live2dQuality,
  Live2dSettings,
} from "./contracts.js";
import { normalizeLive2dScale } from "./layout.js";
import {
  DEFAULT_LIVE2D_MODEL_ID,
  HIYORI_MOTION_GROUP_COUNTS,
  HIYORI_MOTION_GROUPS,
  normalizeLive2dModelId,
} from "./model-catalog.js";

const KEY_PREFIX = "yichen.live2d.settings.v11";
const EXPANDED_ALIAS_PERSON_KEY_PREFIX = "yichen.live2d.settings.v10";
const LEGACY_PERSON_KEY_PREFIX = "yichen.live2d.settings.v9";
const LEGACY_KEYS = [
  "yichen.live2d.settings.v9",
  "yichen.live2d.settings.v8",
  "yichen.live2d.settings.v7",
  "yichen.live2d.settings.v6",
  "yichen.live2d.settings.v5",
  "yichen.live2d.settings.v4",
  "yichen.live2d.settings.v3",
  "yichen.live2d.settings.v2",
  "yichen.live2d.settings.v1",
];
const LEGACY_GLOBAL_OBSERVED_KEY =
  "yichen.live2d.settings.legacy-global-observed.v1";

export type Live2dSettingsStorage = Pick<
  Storage,
  "getItem" | "setItem" | "removeItem"
>;

export type Live2dSettingsChange = Readonly<{
  personId: string;
  settings: Live2dSettings;
}>;

export const LIVE2D_ACTIVITY_CUES: readonly Live2dActivityCue[] = [
  "processing",
  "thinking",
  "tool",
  "reply",
];

export const defaultLive2dActivityBindings: Live2dActivityBindings = {
  processing: { motionGroup: "Idle", motionIndex: 0, expression: "none" },
  thinking: { motionGroup: "Idle", motionIndex: 2, expression: "none" },
  tool: { motionGroup: "Idle", motionIndex: 6, expression: "none" },
  reply: { motionGroup: "TapBody", motionIndex: 0, expression: "none" },
};

export const defaultLive2dSettings: Live2dSettings = {
  enabled: false,
  modelId: DEFAULT_LIVE2D_MODEL_ID,
  runtimeModelPath: null,
  runtimeSessionOwner: null,
  runtimeGeneration: 0,
  alwaysOnTop: true,
  quality: "low",
  scale: 1,
  replyBubbleGeometry: null,
  statusBubbleGeometry: null,
  bubbleFontSize: 14,
  bubbleFontStyle: "system",
  bubbleOpacity: 0.92,
  bubbleBorderColor: "#78c8ed",
  bubbleBackgroundColor: "#f7fbff",
  bubbleDurationMs: 120_000,
  idleMotion: true,
  pointerTracking: false,
  replyMotion: true,
  textLipSync: true,
  lipSyncStrength: 0.72,
  expression: "auto",
  activityBindings: defaultLive2dActivityBindings,
};

const qualities: readonly Live2dQuality[] = ["low", "balanced", "high"];
const bubbleFontStyles: readonly Live2dBubbleFontStyle[] = [
  "system",
  "rounded",
  "serif",
  "monospace",
];
const expressions: readonly Live2dExpression[] = [
  "auto",
  "neutral",
  "happy",
  "focused",
];
const cueExpressions = ["none", ...expressions] as const;
const motionGroups = ["none", ...HIYORI_MOTION_GROUPS] as const;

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

export function normalizeLive2dBubbleGeometry(
  value: unknown,
): Live2dBubbleGeometry | null {
  if (typeof value !== "object" || value === null) return null;
  const source = value as Partial<Record<keyof Live2dBubbleGeometry, unknown>>;
  const x = finiteNumber(source.x, Number.NaN);
  const y = finiteNumber(source.y, Number.NaN);
  const width = finiteNumber(source.width, Number.NaN);
  const height = finiteNumber(source.height, Number.NaN);
  if (![x, y, width, height].every(Number.isFinite)) return null;
  return {
    x: Math.round(clamp(x, -100_000, 100_000)),
    y: Math.round(clamp(y, -100_000, 100_000)),
    width: Math.round(clamp(width, 180, 2_400)),
    height: Math.round(clamp(height, 64, 1_600)),
  };
}

function normalizeActivityBinding(
  value: unknown,
  fallback: Live2dActivityBinding,
): Live2dActivityBinding {
  const source =
    typeof value === "object" && value !== null
      ? (value as Partial<Record<keyof Live2dActivityBinding, unknown>>)
      : {};
  const motionGroupValid = motionGroups.includes(
    source.motionGroup as (typeof motionGroups)[number],
  );
  const motionGroup = motionGroupValid
    ? (source.motionGroup as Live2dActivityBinding["motionGroup"])
    : fallback.motionGroup;
  const maximumIndex =
    motionGroup === "none" ? 0 : HIYORI_MOTION_GROUP_COUNTS[motionGroup] - 1;
  const motionIndex = Math.round(
    clamp(
      finiteNumber(
        motionGroupValid ? source.motionIndex : fallback.motionIndex,
        fallback.motionIndex,
      ),
      0,
      maximumIndex,
    ),
  );
  const expression = cueExpressions.includes(
    source.expression as (typeof cueExpressions)[number],
  )
    ? (source.expression as Live2dActivityBinding["expression"])
    : fallback.expression;
  return { motionGroup, motionIndex, expression };
}

export function normalizeLive2dActivityBindings(
  value: unknown,
): Live2dActivityBindings {
  const source =
    typeof value === "object" && value !== null
      ? (value as Partial<Record<Live2dActivityCue, unknown>>)
      : {};
  return {
    processing: normalizeActivityBinding(
      source.processing,
      defaultLive2dActivityBindings.processing,
    ),
    thinking: normalizeActivityBinding(
      source.thinking,
      defaultLive2dActivityBindings.thinking,
    ),
    tool: normalizeActivityBinding(
      source.tool,
      defaultLive2dActivityBindings.tool,
    ),
    reply: normalizeActivityBinding(
      source.reply,
      defaultLive2dActivityBindings.reply,
    ),
  };
}

export function normalizeLive2dSettings(value: unknown): Live2dSettings {
  const source =
    typeof value === "object" && value !== null
      ? (value as Partial<Record<keyof Live2dSettings, unknown>>)
      : {};
  const quality = qualities.includes(source.quality as Live2dQuality)
    ? (source.quality as Live2dQuality)
    : defaultLive2dSettings.quality;
  const expression = expressions.includes(source.expression as Live2dExpression)
    ? (source.expression as Live2dExpression)
    : defaultLive2dSettings.expression;
  return {
    enabled:
      typeof source.enabled === "boolean"
        ? source.enabled
        : defaultLive2dSettings.enabled,
    modelId: normalizeLive2dModelId(source.modelId),
    // Runtime paths are resolved by the native managed-model library at apply
    // time. A stored or user-provided path is never trusted.
    runtimeModelPath: null,
    runtimeSessionOwner: null,
    runtimeGeneration: 0,
    alwaysOnTop:
      typeof source.alwaysOnTop === "boolean"
        ? source.alwaysOnTop
        : defaultLive2dSettings.alwaysOnTop,
    quality,
    scale: normalizeLive2dScale(
      finiteNumber(source.scale, defaultLive2dSettings.scale),
    ),
    replyBubbleGeometry: normalizeLive2dBubbleGeometry(
      source.replyBubbleGeometry,
    ),
    statusBubbleGeometry: normalizeLive2dBubbleGeometry(
      source.statusBubbleGeometry,
    ),
    bubbleFontSize: clamp(
      finiteNumber(source.bubbleFontSize, defaultLive2dSettings.bubbleFontSize),
      10,
      32,
    ),
    bubbleFontStyle: bubbleFontStyles.includes(
      source.bubbleFontStyle as Live2dBubbleFontStyle,
    )
      ? (source.bubbleFontStyle as Live2dBubbleFontStyle)
      : defaultLive2dSettings.bubbleFontStyle,
    bubbleOpacity: clamp(
      finiteNumber(source.bubbleOpacity, defaultLive2dSettings.bubbleOpacity),
      0.2,
      1,
    ),
    bubbleBorderColor: normalizeColor(
      source.bubbleBorderColor,
      defaultLive2dSettings.bubbleBorderColor,
    ),
    bubbleBackgroundColor: normalizeColor(
      source.bubbleBackgroundColor,
      defaultLive2dSettings.bubbleBackgroundColor,
    ),
    bubbleDurationMs: clamp(
      finiteNumber(
        source.bubbleDurationMs,
        defaultLive2dSettings.bubbleDurationMs,
      ),
      120_000,
      3_600_000,
    ),
    idleMotion:
      typeof source.idleMotion === "boolean"
        ? source.idleMotion
        : defaultLive2dSettings.idleMotion,
    pointerTracking:
      typeof source.pointerTracking === "boolean"
        ? source.pointerTracking
        : defaultLive2dSettings.pointerTracking,
    replyMotion:
      typeof source.replyMotion === "boolean"
        ? source.replyMotion
        : defaultLive2dSettings.replyMotion,
    textLipSync:
      typeof source.textLipSync === "boolean"
        ? source.textLipSync
        : defaultLive2dSettings.textLipSync,
    lipSyncStrength: clamp(
      finiteNumber(
        source.lipSyncStrength,
        defaultLive2dSettings.lipSyncStrength,
      ),
      0,
      1,
    ),
    expression,
    activityBindings: normalizeLive2dActivityBindings(source.activityBindings),
  };
}

function readStoredSettings(
  personId: string,
  storage: Live2dSettingsStorage,
): unknown {
  const current = storage.getItem(live2dSettingsStorageKey(personId));
  if (current !== null) {
    return JSON.parse(current);
  }
  const expandedAliasSettings = storage.getItem(
    `${EXPANDED_ALIAS_PERSON_KEY_PREFIX}:${encodeURIComponent(
      validateLive2dPersonId(personId),
    )}`,
  );
  if (expandedAliasSettings !== null) {
    return migrateExpandedMotionAliases(JSON.parse(expandedAliasSettings));
  }
  const legacyPersonSettings = storage.getItem(
    `${LEGACY_PERSON_KEY_PREFIX}:${encodeURIComponent(
      validateLive2dPersonId(personId),
    )}`,
  );
  if (legacyPersonSettings !== null) {
    return JSON.parse(legacyPersonSettings);
  }
  if (storage.getItem(LEGACY_GLOBAL_OBSERVED_KEY) !== null) {
    return {};
  }
  const legacyKey = LEGACY_KEYS.find((key) => storage.getItem(key) !== null);
  if (legacyKey === undefined) {
    return {};
  }
  storage.setItem(
    LEGACY_GLOBAL_OBSERVED_KEY,
    JSON.stringify({
      schemaVersion: 1,
      disposition: "not_imported",
      sourceKey: legacyKey,
    }),
  );
  return {};
}

function migrateExpandedMotionAliases(value: unknown): unknown {
  if (typeof value !== "object" || value === null) return value;
  const settings = value as Record<string, unknown>;
  if (
    typeof settings.activityBindings !== "object" ||
    settings.activityBindings === null
  ) {
    return value;
  }
  const migratedBindings = Object.fromEntries(
    Object.entries(settings.activityBindings).map(([cue, binding]) => {
      if (typeof binding !== "object" || binding === null) {
        return [cue, binding];
      }
      const source = binding as Record<string, unknown>;
      const group = source.motionGroup;
      const index =
        typeof source.motionIndex === "number" &&
        Number.isInteger(source.motionIndex)
          ? source.motionIndex
          : 0;
      const mapped =
        group === "Idle"
          ? index === 2
            ? (["Idle", 3] as const)
            : (["Idle", index] as const)
          : group === "Flick"
            ? (["Idle", 2] as const)
            : group === "FlickDown"
              ? (["TapBody", 0] as const)
              : group === "FlickUp"
                ? (["Idle", 4] as const)
                : group === "Tap"
                  ? (["Idle", index === 1 ? 6 : 5] as const)
                  : group === "Tap@Body"
                    ? (["Idle", 7] as const)
                    : group === "Flick@Body"
                      ? (["Idle", 8] as const)
                      : null;
      return mapped === null
        ? [cue, binding]
        : [
            cue,
            {
              ...source,
              motionGroup: mapped[0],
              motionIndex: mapped[1],
              expression: "none",
            },
          ];
    }),
  );
  return { ...settings, activityBindings: migratedBindings };
}

export function live2dSettingsStorageKey(personId: string): string {
  return `${KEY_PREFIX}:${encodeURIComponent(validateLive2dPersonId(personId))}`;
}

export function loadLive2dSettings(
  personId: string,
  storage: Live2dSettingsStorage = resolveLive2dSettingsStorage(),
): Live2dSettings {
  try {
    return normalizeLive2dSettings(readStoredSettings(personId, storage));
  } catch {
    return defaultLive2dSettings;
  }
}

export function saveLive2dSettings(
  personId: string,
  value: Live2dSettings,
  storage: Live2dSettingsStorage = resolveLive2dSettingsStorage(),
): void {
  const normalized = normalizeLive2dSettings(value);
  const validatedPersonId = validateLive2dPersonId(personId);
  storage.setItem(
    live2dSettingsStorageKey(validatedPersonId),
    JSON.stringify(normalized),
  );
  if (typeof CustomEvent !== "undefined") {
    globalThis.dispatchEvent?.(
      new CustomEvent<Live2dSettingsChange>("yichen:live2d-settings", {
        detail: { personId: validatedPersonId, settings: normalized },
      }),
    );
  }
}

export function validateLive2dPersonId(personId: string): string {
  if (!/^[0-9a-f]{64}$/.test(personId)) {
    throw new Error("live2d.person_id_invalid");
  }
  return personId;
}

function resolveLive2dSettingsStorage(): Live2dSettingsStorage {
  return globalThis.localStorage;
}
