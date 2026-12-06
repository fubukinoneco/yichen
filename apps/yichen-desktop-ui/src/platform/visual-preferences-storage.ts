import { applyColorTheme } from "../design/color-themes.js";
import {
  defaultVisualPreferences,
  normalizeVisualPreferences,
  VISUAL_PREFERENCES_SCHEMA_VERSION,
  type VisualPreferences,
} from "../design/visual-preferences.js";

const storagePrefix = "yichen.visual-preferences.v1.";

export const visualPreferencesStorage = {
  load(personId: string): VisualPreferences {
    const fallback = systemDefault();
    try {
      const stored = globalThis.localStorage?.getItem(storageKey(personId));
      if (stored === null || stored === undefined) return fallback;
      const parsed: unknown = JSON.parse(stored);
      if (!hasBooleanReduceMotion(parsed)) return fallback;
      const normalized = normalizeVisualPreferences(
        parsed,
        fallback.reduceMotion,
      );
      // Retire the old global palette without touching asset references or other identity data.
      return typeof parsed.schemaVersion === "number" &&
        parsed.schemaVersion >= VISUAL_PREFERENCES_SCHEMA_VERSION
        ? normalized
        : applyColorTheme(normalized, "qionghua-white");
    } catch {
      return fallback;
    }
  },

  save(personId: string, preferences: VisualPreferences): void {
    globalThis.localStorage?.setItem(
      storageKey(personId),
      JSON.stringify(normalizeVisualPreferences(preferences)),
    );
  },
};

function storageKey(personId: string): string {
  if (!/^[0-9a-f]{64}$/.test(personId)) {
    throw new Error("invalid person identifier");
  }
  return `${storagePrefix}${personId}`;
}

function systemDefault(): VisualPreferences {
  const reduceMotion =
    globalThis.matchMedia?.("(prefers-reduced-motion: reduce)").matches ??
    defaultVisualPreferences.reduceMotion;
  return normalizeVisualPreferences({
    ...defaultVisualPreferences,
    reduceMotion,
  });
}

function hasBooleanReduceMotion(value: unknown): value is VisualPreferences {
  return (
    typeof value === "object" &&
    value !== null &&
    "reduceMotion" in value &&
    typeof value.reduceMotion === "boolean"
  );
}
