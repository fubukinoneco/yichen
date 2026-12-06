import { deleteVisualImagesForOwner } from "../platform/visual-image-assets.js";
import {
  defaultGlobalVisualSurfaces,
  normalizeOpacity,
  normalizeVisualSurfaceAppearance,
  type VisualBackgroundAppearance,
} from "./visual-preferences.js";

const STORAGE_PREFIX = "yichen.instance-visual.v1.";
const BROWSER_STORAGE_PREFIX = "yichen.browser-instance-visual.v2.";
const INSTANCE_VISUAL_SCHEMA_VERSION = 2;
const OWNER_REF_PATTERN = /^(browser|component|module):[A-Za-z0-9._:-]{1,160}$/;

export type InstanceVisualPreferences = Readonly<{
  schemaVersion?: number;
  windowOpacity: number;
  viewport: VisualBackgroundAppearance;
  subpage: VisualBackgroundAppearance;
}>;

export type BrowserVisualPreferences = Readonly<{
  schemaVersion?: number;
  windowOpacity: number;
}>;

export type InstanceVisualSlot = "viewport" | "subpage";

export const defaultInstanceVisualPreferences: InstanceVisualPreferences = {
  schemaVersion: INSTANCE_VISUAL_SCHEMA_VERSION,
  windowOpacity: 1,
  viewport: {
    ...defaultGlobalVisualSurfaces.desktop,
    color: "#f3f6f7",
    textColor: "#223038",
  },
  subpage: {
    ...defaultGlobalVisualSurfaces.desktop,
    color: "#f5f7f8",
    textColor: "#223038",
  },
};

export const defaultBrowserVisualPreferences: BrowserVisualPreferences = {
  schemaVersion: INSTANCE_VISUAL_SCHEMA_VERSION,
  windowOpacity: 1,
};

const legacyInstanceDefaults = {
  viewport: { color: "#272d31", textColor: "#f2f5f7" },
  subpage: { color: "#22282c", textColor: "#e8edf0" },
} as const;

export const instanceVisualPreferencesStorage = {
  load(personId: string, ownerRef: string): InstanceVisualPreferences {
    validateRichOwner(ownerRef);
    return normalizeInstanceVisualPreferences(readStored(personId, ownerRef));
  },

  save(
    personId: string,
    ownerRef: string,
    preferences: InstanceVisualPreferences,
  ): void {
    validateRichOwner(ownerRef);
    writeStored(
      personId,
      ownerRef,
      normalizeInstanceVisualPreferences(preferences),
    );
  },

  remove(personId: string, ownerRef: string): void {
    validateRichOwner(ownerRef);
    removeStored(personId, ownerRef);
  },
};

export const browserVisualPreferencesStorage = {
  load(personId: string, ownerRef: string): BrowserVisualPreferences {
    validateBrowserOwner(ownerRef);
    return normalizeBrowserVisualPreferences(readStored(personId, ownerRef));
  },

  save(
    personId: string,
    ownerRef: string,
    preferences: BrowserVisualPreferences,
  ): void {
    validateBrowserOwner(ownerRef);
    writeStored(
      personId,
      ownerRef,
      normalizeBrowserVisualPreferences(preferences),
    );
  },

  remove(personId: string, ownerRef: string): void {
    validateBrowserOwner(ownerRef);
    removeStored(personId, ownerRef);
  },
};

export async function migrateBrowserVisualPreferences(
  personId: string,
  browserInstanceId: string,
): Promise<void> {
  const ownerRef = instanceVisualOwnerRef("browser", browserInstanceId);
  const raw = readStored(personId, ownerRef);
  if (raw === null && !hasStoredValue(personId, ownerRef)) return;
  if (isCurrentBrowserPreferences(raw)) return;
  const preferences = normalizeBrowserVisualPreferences(raw);
  await deleteVisualImagesForOwner({
    kind: "instance",
    id: instanceAssetOwnerId(personId, ownerRef),
  });
  browserVisualPreferencesStorage.save(personId, ownerRef, preferences);
}

export async function destroyInstanceVisualPreferences(
  personId: string,
  ownerRef: string,
): Promise<void> {
  validatePersonAndOwner(personId, ownerRef);
  let failed = false;
  try {
    removeStored(personId, ownerRef);
  } catch {
    failed = true;
  }
  try {
    await deleteVisualImagesForOwner({
      kind: "instance",
      id: instanceAssetOwnerId(personId, ownerRef),
    });
  } catch {
    failed = true;
  }
  if (failed) throw new Error("visual.instance_cleanup_incomplete");
}

export function instanceAssetOwnerId(
  personId: string,
  ownerRef: string,
): string {
  validatePersonAndOwner(personId, ownerRef);
  return `${personId}.${ownerRef}`;
}

export function normalizeInstanceVisualPreferences(
  value: unknown,
): InstanceVisualPreferences {
  const source = isRecord(value) ? value : {};
  const migrateLegacyDefaults =
    source.schemaVersion !== INSTANCE_VISUAL_SCHEMA_VERSION;
  return {
    schemaVersion: INSTANCE_VISUAL_SCHEMA_VERSION,
    windowOpacity: normalizeWindowOpacity(source.windowOpacity),
    viewport: normalizeVisualSurfaceAppearance(
      migrateLegacyInstanceAppearance(
        source.viewport,
        legacyInstanceDefaults.viewport,
        defaultInstanceVisualPreferences.viewport,
        migrateLegacyDefaults,
      ),
      defaultInstanceVisualPreferences.viewport,
    ),
    subpage: normalizeVisualSurfaceAppearance(
      migrateLegacyInstanceAppearance(
        source.subpage,
        legacyInstanceDefaults.subpage,
        defaultInstanceVisualPreferences.subpage,
        migrateLegacyDefaults,
      ),
      defaultInstanceVisualPreferences.subpage,
    ),
  };
}

function migrateLegacyInstanceAppearance(
  value: unknown,
  legacy: Readonly<{ color: string; textColor: string }>,
  replacement: Readonly<{ color: string; textColor: string }>,
  enabled: boolean,
): unknown {
  if (!enabled || !isRecord(value)) return value;
  const color =
    typeof value.color === "string" ? value.color.toLowerCase() : "";
  const textColor =
    typeof value.textColor === "string" ? value.textColor.toLowerCase() : "";
  if (color !== legacy.color || textColor !== legacy.textColor) return value;
  return {
    ...value,
    color: replacement.color,
    textColor: replacement.textColor,
  };
}

export function normalizeBrowserVisualPreferences(
  value: unknown,
): BrowserVisualPreferences {
  const source = isRecord(value) ? value : {};
  return {
    schemaVersion: INSTANCE_VISUAL_SCHEMA_VERSION,
    windowOpacity: normalizeWindowOpacity(source.windowOpacity),
  };
}

function normalizeWindowOpacity(value: unknown): number {
  return Math.max(0.2, normalizeOpacity(value, 1));
}

export function instanceVisualOwnerRef(
  kind: "browser" | "component" | "module",
  instanceId: string,
): string {
  const ownerRef = `${kind}:${instanceId}`;
  if (!OWNER_REF_PATTERN.test(ownerRef)) {
    throw new Error("visual.instance_owner_invalid");
  }
  return ownerRef;
}

export function isInstanceOwnedVisualRef(ownerRef: string): boolean {
  return /^(component|module):[A-Za-z0-9._:-]{1,160}$/.test(ownerRef);
}

export function isBrowserVisualRef(ownerRef: string): boolean {
  return /^browser:[A-Za-z0-9._:-]{1,160}$/.test(ownerRef);
}

export const INSTANCE_VISUAL_CHANGE_EVENT = "yichen:instance-visual-changed";

export type InstanceVisualChangeDetail = Readonly<{
  personId: string;
  ownerRef: string;
}>;

function readStored(personId: string, ownerRef: string): unknown {
  try {
    const stored = globalThis.localStorage?.getItem(
      storageKey(personId, ownerRef),
    );
    return stored === null || stored === undefined ? null : JSON.parse(stored);
  } catch {
    return null;
  }
}

function hasStoredValue(personId: string, ownerRef: string): boolean {
  try {
    const stored = globalThis.localStorage?.getItem(
      storageKey(personId, ownerRef),
    );
    return stored !== null && stored !== undefined;
  } catch {
    return false;
  }
}

function writeStored(personId: string, ownerRef: string, value: unknown): void {
  globalThis.localStorage?.setItem(
    storageKey(personId, ownerRef),
    JSON.stringify(value),
  );
  dispatchInstanceVisualChange(personId, ownerRef);
}

function removeStored(personId: string, ownerRef: string): void {
  globalThis.localStorage?.removeItem(storageKey(personId, ownerRef));
  dispatchInstanceVisualChange(personId, ownerRef);
}

function dispatchInstanceVisualChange(personId: string, ownerRef: string) {
  if (
    typeof globalThis.dispatchEvent !== "function" ||
    typeof globalThis.CustomEvent !== "function"
  )
    return;
  globalThis.dispatchEvent(
    new CustomEvent<InstanceVisualChangeDetail>(INSTANCE_VISUAL_CHANGE_EVENT, {
      detail: { personId, ownerRef },
    }),
  );
}

function storageKey(personId: string, ownerRef: string): string {
  validatePersonAndOwner(personId, ownerRef);
  const prefix = isBrowserVisualRef(ownerRef)
    ? BROWSER_STORAGE_PREFIX
    : STORAGE_PREFIX;
  return `${prefix}${personId}.${ownerRef}`;
}

function validateRichOwner(ownerRef: string) {
  if (!isInstanceOwnedVisualRef(ownerRef)) {
    throw new Error("visual.instance_owner_invalid");
  }
}

function validateBrowserOwner(ownerRef: string) {
  if (!isBrowserVisualRef(ownerRef)) {
    throw new Error("visual.instance_owner_invalid");
  }
}

function validatePersonAndOwner(personId: string, ownerRef: string) {
  if (!/^[0-9a-f]{64}$/.test(personId)) {
    throw new Error("visual.person_invalid");
  }
  if (!OWNER_REF_PATTERN.test(ownerRef)) {
    throw new Error("visual.instance_owner_invalid");
  }
}

function isCurrentBrowserPreferences(value: unknown): boolean {
  if (!isRecord(value)) return false;
  return (
    value.schemaVersion === INSTANCE_VISUAL_SCHEMA_VERSION &&
    !("viewport" in value) &&
    !("subpage" in value)
  );
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}
