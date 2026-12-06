import type {
  AiAvatarCommitPayload,
  AiAvatarDesktopPetSettings,
} from "./contracts.js";
import { reportDesktopPetError } from "./desktop-pet-diagnostics.js";
import {
  DESKTOP_PET_ACTION_CUES,
  type DesktopPetActionCue,
} from "./desktop-pet-pack.js";
import { DEFAULT_DESKTOP_PET_PACK_BASE_URL } from "./desktop-pet-runtime.js";
import {
  type AiAvatarManagedModelRuntimeResource,
  managedAvatarPackageId,
  resolveManagedAvatarModelRuntime,
} from "./model-library.js";
import {
  defaultAiAvatarSettings,
  normalizeAiAvatarSettings,
} from "./settings.js";

export const DESKTOP_PET_SURFACE_SCHEMA_VERSION = 1 as const;
export const DESKTOP_PET_SURFACE_INTENT_STORAGE_KEY =
  "yichen.ai-avatar.desktop-pet-surface-intent.v1" as const;
export const DESKTOP_PET_SURFACE_INTENT_TTL_MS = 30_000;

export type DesktopPetSurfaceState = Readonly<{
  schemaVersion: typeof DESKTOP_PET_SURFACE_SCHEMA_VERSION;
  sessionOwner: string;
  generation: number;
  active: boolean;
  modelId: string;
  packBaseUrl: string;
  settings: AiAvatarDesktopPetSettings;
}>;

export type DesktopPetSurfaceAction = Readonly<{
  sessionOwner: string;
  generation: number;
  sequence: number;
  cue: DesktopPetActionCue;
}>;

type SurfaceIntent = Readonly<{
  expiresAt: number;
  state: DesktopPetSurfaceState;
}>;

type IntentStorage = Pick<Storage, "getItem" | "setItem" | "removeItem">;
type DesktopPetRuntimeResourceResolver = (
  mode: "desktopPet",
  modelId: string,
) => Promise<AiAvatarManagedModelRuntimeResource>;

export type DesktopPetSurfaceResolveOptions = Readonly<{
  sessionOwner: string;
  resolveRuntimeResource?: DesktopPetRuntimeResourceResolver;
}>;

const DESKTOP_PET_MANAGED_FORMAT = "codex-pet-v2";
const DESKTOP_PET_MANAGED_ENTRY_FILE = "pet.json";
const WINDOWS_MANAGED_RESOURCE_ORIGIN = "http://yichen-avatar.localhost";
const CUSTOM_MANAGED_RESOURCE_ORIGIN = "yichen-avatar://localhost";

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function ownValue(source: Record<string, unknown>, key: string): unknown {
  return Object.hasOwn(source, key) ? source[key] : undefined;
}

function normalizeGeneration(value: unknown): number | null {
  return typeof value === "number" &&
    Number.isSafeInteger(value) &&
    value >= 0 &&
    value <= Number.MAX_SAFE_INTEGER
    ? value
    : null;
}

function normalizeSessionOwner(value: unknown): string | null {
  return typeof value === "string" &&
    value.length >= 8 &&
    value.length <= 128 &&
    /^(?:native:[1-9][0-9]{0,19}|browser:[a-z0-9][a-z0-9._-]{0,119})$/i.test(
      value,
    )
    ? value
    : null;
}

function encodeManagedResourceSegment(value: string): string {
  return [...value]
    .map((character) =>
      /^[a-z0-9]$/i.test(character)
        ? character
        : `%${character.charCodeAt(0).toString(16).toUpperCase().padStart(2, "0")}`,
    )
    .join("");
}

function managedDesktopPetPath(packageId: string, entryFile = ""): string {
  const directory = [
    encodeManagedResourceSegment("desktop-pet"),
    encodeManagedResourceSegment(packageId),
  ].join("/");
  return `/${directory}/${entryFile ? encodeManagedResourceSegment(entryFile) : ""}`;
}

function isControlledManagedResourceUrl(
  value: string,
  packageId: string,
  entryFile = "",
): boolean {
  try {
    const url = new URL(value);
    if (
      url.username !== "" ||
      url.password !== "" ||
      url.port !== "" ||
      url.search !== "" ||
      url.hash !== "" ||
      url.pathname !== managedDesktopPetPath(packageId, entryFile)
    ) {
      return false;
    }
    return (
      (url.protocol === "http:" &&
        url.origin === WINDOWS_MANAGED_RESOURCE_ORIGIN) ||
      (url.protocol === "yichen-avatar:" &&
        `${url.protocol}//${url.host}` === CUSTOM_MANAGED_RESOURCE_ORIGIN)
    );
  } catch {
    return false;
  }
}

export function desktopPetManagedPackBaseUrl(
  modelId: string,
  resource: AiAvatarManagedModelRuntimeResource,
): string {
  const packageId = managedAvatarPackageId(modelId);
  if (
    packageId === null ||
    resource.schemaVersion !== DESKTOP_PET_SURFACE_SCHEMA_VERSION ||
    resource.mode !== "desktopPet" ||
    resource.id !== packageId ||
    resource.format !== DESKTOP_PET_MANAGED_FORMAT ||
    resource.entryFile !== DESKTOP_PET_MANAGED_ENTRY_FILE ||
    !isControlledManagedResourceUrl(
      resource.entryUrl,
      packageId,
      DESKTOP_PET_MANAGED_ENTRY_FILE,
    )
  ) {
    throw new Error("desktop_pet.managed_resource_invalid");
  }
  return new URL(".", resource.entryUrl).href;
}

function isDesktopPetModelSourceValid(
  modelId: string,
  packBaseUrl: string,
): boolean {
  if (modelId === "xiaochen") {
    return packBaseUrl === DEFAULT_DESKTOP_PET_PACK_BASE_URL;
  }
  const packageId = managedAvatarPackageId(modelId);
  return (
    packageId !== null && isControlledManagedResourceUrl(packBaseUrl, packageId)
  );
}

export function createDesktopPetSurfaceState(
  payload: AiAvatarCommitPayload,
  generation: number,
  sessionOwner: string,
  active = true,
): DesktopPetSurfaceState {
  if (
    active &&
    (payload.runtime.effectiveMode !== "desktop_pet" ||
      payload.runtime.backend?.effectiveBackend !== "cpu" ||
      payload.settings.selectedMode !== "desktopPet")
  ) {
    throw new Error("desktop_pet.runtime_selection_invalid");
  }
  const settings = payload.settings.modeSettings.desktopPet;
  if (settings.modelId !== "xiaochen") {
    throw new Error("desktop_pet.model_unavailable");
  }
  const safeGeneration = normalizeGeneration(generation);
  const safeSessionOwner = normalizeSessionOwner(sessionOwner);
  if (safeGeneration === null || safeSessionOwner === null) {
    throw new Error("desktop_pet.surface_generation_invalid");
  }
  return {
    schemaVersion: DESKTOP_PET_SURFACE_SCHEMA_VERSION,
    sessionOwner: safeSessionOwner,
    generation: safeGeneration,
    active,
    modelId: "xiaochen",
    packBaseUrl: DEFAULT_DESKTOP_PET_PACK_BASE_URL,
    settings,
  };
}

export async function resolveDesktopPetSurfaceState(
  payload: AiAvatarCommitPayload,
  generation: number,
  active = true,
  options: DesktopPetSurfaceResolveOptions,
): Promise<DesktopPetSurfaceState> {
  const settings = payload.settings.modeSettings.desktopPet;
  const modelId = settings.modelId;
  if (modelId === "xiaochen") {
    return createDesktopPetSurfaceState(
      payload,
      generation,
      options.sessionOwner,
      active,
    );
  }
  if (
    active &&
    (payload.runtime.effectiveMode !== "desktop_pet" ||
      payload.runtime.backend?.effectiveBackend !== "cpu" ||
      payload.settings.selectedMode !== "desktopPet")
  ) {
    throw new Error("desktop_pet.runtime_selection_invalid");
  }
  const safeGeneration = normalizeGeneration(generation);
  const safeSessionOwner = normalizeSessionOwner(options.sessionOwner);
  if (
    safeGeneration === null ||
    safeSessionOwner === null ||
    typeof modelId !== "string" ||
    managedAvatarPackageId(modelId) === null
  ) {
    throw new Error(
      safeGeneration === null || safeSessionOwner === null
        ? "desktop_pet.surface_generation_invalid"
        : "desktop_pet.model_unavailable",
    );
  }
  const resource = await (
    options.resolveRuntimeResource ?? resolveManagedAvatarModelRuntime
  )("desktopPet", modelId);
  return {
    schemaVersion: DESKTOP_PET_SURFACE_SCHEMA_VERSION,
    sessionOwner: safeSessionOwner,
    generation: safeGeneration,
    active,
    modelId,
    packBaseUrl: desktopPetManagedPackBaseUrl(modelId, resource),
    settings,
  };
}

export function normalizeDesktopPetSurfaceState(
  value: unknown,
): DesktopPetSurfaceState | null {
  if (!isRecord(value)) return null;
  try {
    const schemaVersion = ownValue(value, "schemaVersion");
    const sessionOwner = normalizeSessionOwner(ownValue(value, "sessionOwner"));
    const generation = normalizeGeneration(ownValue(value, "generation"));
    const active = ownValue(value, "active");
    const modelId = ownValue(value, "modelId");
    const packBaseUrl = ownValue(value, "packBaseUrl");
    const rawSettings = ownValue(value, "settings");
    if (
      schemaVersion !== DESKTOP_PET_SURFACE_SCHEMA_VERSION ||
      sessionOwner === null ||
      generation === null ||
      typeof active !== "boolean" ||
      typeof modelId !== "string" ||
      typeof packBaseUrl !== "string" ||
      !isRecord(rawSettings)
    ) {
      return null;
    }
    const normalized = normalizeAiAvatarSettings({
      modeSettings: { desktopPet: rawSettings },
    }).modeSettings.desktopPet;
    if (
      normalized.modelId !== modelId ||
      !isDesktopPetModelSourceValid(modelId, packBaseUrl)
    ) {
      return null;
    }
    return {
      schemaVersion: DESKTOP_PET_SURFACE_SCHEMA_VERSION,
      sessionOwner,
      generation,
      active,
      modelId,
      packBaseUrl,
      settings: normalized,
    };
  } catch (error) {
    reportDesktopPetError("surface-state-parse", error);
    return null;
  }
}

export function normalizeDesktopPetSurfaceAction(
  value: unknown,
): DesktopPetSurfaceAction | null {
  if (!isRecord(value)) return null;
  try {
    const sessionOwner = normalizeSessionOwner(ownValue(value, "sessionOwner"));
    const generation = normalizeGeneration(ownValue(value, "generation"));
    const sequence = normalizeGeneration(ownValue(value, "sequence"));
    const cue = ownValue(value, "cue");
    if (
      sessionOwner === null ||
      generation === null ||
      generation === 0 ||
      sequence === null ||
      sequence === 0 ||
      !DESKTOP_PET_ACTION_CUES.includes(cue as DesktopPetActionCue)
    ) {
      return null;
    }
    return {
      sessionOwner,
      generation,
      sequence,
      cue: cue as DesktopPetActionCue,
    };
  } catch (error) {
    reportDesktopPetError("surface-action-parse", error);
    return null;
  }
}

export function writeDesktopPetSurfaceIntent(
  state: DesktopPetSurfaceState,
  storage: IntentStorage | null = browserStorage(),
  nowMs = Date.now(),
): void {
  if (storage === null) return;
  const intent: SurfaceIntent = {
    expiresAt: nowMs + DESKTOP_PET_SURFACE_INTENT_TTL_MS,
    state,
  };
  try {
    storage.setItem(
      DESKTOP_PET_SURFACE_INTENT_STORAGE_KEY,
      JSON.stringify(intent),
    );
  } catch (error) {
    reportDesktopPetError("intent-write", error);
  }
}

export function readDesktopPetSurfaceIntent(
  storage: IntentStorage | null = browserStorage(),
  nowMs = Date.now(),
): DesktopPetSurfaceState | null {
  if (storage === null) return null;
  try {
    const raw = storage.getItem(DESKTOP_PET_SURFACE_INTENT_STORAGE_KEY);
    if (raw === null || raw.length > 32 * 1024) return null;
    const parsed = JSON.parse(raw) as unknown;
    if (!isRecord(parsed)) return null;
    const expiresAt = ownValue(parsed, "expiresAt");
    if (
      typeof expiresAt !== "number" ||
      !Number.isFinite(expiresAt) ||
      expiresAt < nowMs ||
      expiresAt > nowMs + DESKTOP_PET_SURFACE_INTENT_TTL_MS
    ) {
      storage.removeItem(DESKTOP_PET_SURFACE_INTENT_STORAGE_KEY);
      return null;
    }
    const state = normalizeDesktopPetSurfaceState(ownValue(parsed, "state"));
    if (state === null || !state.active) {
      storage.removeItem(DESKTOP_PET_SURFACE_INTENT_STORAGE_KEY);
      return null;
    }
    return state;
  } catch (error) {
    reportDesktopPetError("intent-read", error);
    return null;
  }
}

export function clearDesktopPetSurfaceIntent(
  storage: IntentStorage | null = browserStorage(),
): void {
  try {
    storage?.removeItem(DESKTOP_PET_SURFACE_INTENT_STORAGE_KEY);
  } catch (error) {
    reportDesktopPetError("intent-clear", error);
  }
}

function browserStorage(): IntentStorage | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch (error) {
    reportDesktopPetError("intent-storage", error);
    return null;
  }
}

export function inactiveDesktopPetSurfaceState(
  generation: number,
  sessionOwner: string,
): DesktopPetSurfaceState {
  const safeSessionOwner = normalizeSessionOwner(sessionOwner);
  if (safeSessionOwner === null) {
    throw new Error("desktop_pet.surface_session_invalid");
  }
  return {
    schemaVersion: DESKTOP_PET_SURFACE_SCHEMA_VERSION,
    sessionOwner: safeSessionOwner,
    generation: normalizeGeneration(generation) ?? 0,
    active: false,
    modelId: "xiaochen",
    packBaseUrl: DEFAULT_DESKTOP_PET_PACK_BASE_URL,
    settings: defaultAiAvatarSettings.modeSettings.desktopPet,
  };
}

export function selectDesktopPetSurfaceState(
  current: DesktopPetSurfaceState | null,
  incoming: DesktopPetSurfaceState,
): DesktopPetSurfaceState {
  return current !== null &&
    current.sessionOwner === incoming.sessionOwner &&
    incoming.generation < current.generation
    ? current
    : incoming;
}

export function desktopPetSurfaceRuntimeKey(
  state: Pick<
    DesktopPetSurfaceState,
    "sessionOwner" | "generation" | "packBaseUrl"
  >,
): string {
  return `${state.sessionOwner}:${state.generation}:${state.packBaseUrl}`;
}

export function shouldAcceptDesktopPetSurfaceAction(
  state: Pick<DesktopPetSurfaceState, "sessionOwner" | "generation">,
  cursor: Pick<
    DesktopPetSurfaceAction,
    "sessionOwner" | "generation" | "sequence"
  >,
  action: DesktopPetSurfaceAction,
): boolean {
  return (
    action.sessionOwner === state.sessionOwner &&
    action.generation === state.generation &&
    (action.sessionOwner !== cursor.sessionOwner ||
      action.generation !== cursor.generation ||
      action.sequence > cursor.sequence)
  );
}
