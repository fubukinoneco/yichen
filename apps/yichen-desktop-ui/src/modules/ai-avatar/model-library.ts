import {
  hasNativeAiAvatarModelLibraryRuntime,
  openAiAvatarModelLibraryDirectory,
  readAiAvatarModelLibraryStatus,
  refreshAiAvatarModelLibraryRuntime,
  resolveAiAvatarModelLibraryResource,
} from "../../platform/ai-avatar-model-library-runtime.js";
import type { AiAvatarMode } from "./contracts.js";

export const AI_AVATAR_MODEL_LIBRARY_SCHEMA_VERSION = 1;

export type AiAvatarManagedModelReleaseGate = Readonly<{
  code: string;
  blocking: boolean;
}>;

export type AiAvatarManagedModel = Readonly<{
  id: string;
  displayName: string;
  entryFile: string;
  format: string;
  validationLevel: "structural";
  releaseGate: AiAvatarManagedModelReleaseGate | null;
}>;

export type AiAvatarRejectedModelPackage = Readonly<{
  packageName: string;
  code: string;
}>;

export type AiAvatarModelLibraryStatus = Readonly<{
  schemaVersion: number;
  available: boolean;
  modes: ReadonlyArray<AiAvatarMode>;
}>;

export type AiAvatarModelScanResult = Readonly<{
  schemaVersion: number;
  mode: AiAvatarMode;
  models: ReadonlyArray<AiAvatarManagedModel>;
  rejected: ReadonlyArray<AiAvatarRejectedModelPackage>;
}>;

export type AiAvatarManagedModelRuntimeResource = Readonly<{
  schemaVersion: number;
  mode: AiAvatarMode;
  id: string;
  format: string;
  entryFile: string;
  entryUrl: string;
}>;

const MANAGED_MODEL_ID_PREFIX = "managed.";
const MANAGED_PACKAGE_ID = /^[a-z0-9][a-z0-9_-]{0,63}$/i;
const AUTO_SCAN_CACHE_MS = 10_000;
const scanInFlight = new Map<AiAvatarMode, Promise<AiAvatarModelScanResult>>();
const scanCache = new Map<
  AiAvatarMode,
  Readonly<{ result: AiAvatarModelScanResult; expiresAt: number }>
>();

function immutableSet<T>(values: Iterable<T>): ReadonlySet<T> {
  const source = new Set(values);
  const view: ReadonlySet<T> = Object.freeze({
    get size() {
      return source.size;
    },
    has(value: T) {
      return source.has(value);
    },
    entries() {
      return source.entries();
    },
    keys() {
      return source.keys();
    },
    values() {
      return source.values();
    },
    forEach(
      callbackfn: (value: T, value2: T, set: ReadonlySet<T>) => void,
      thisArg?: unknown,
    ) {
      source.forEach((value) => {
        callbackfn.call(thisArg, value, value, view);
      });
    },
    [Symbol.iterator]() {
      return source[Symbol.iterator]();
    },
    [Symbol.toStringTag]: "Set",
  });
  return view;
}

/**
 * Managed-directory packages stay unselectable until the renderer for that
 * mode can consume a validated managed resource key. Scanning alone is not a
 * claim that a model is runnable.
 */
export const AI_AVATAR_MANAGED_MODEL_RUNTIME_FORMATS: Readonly<
  Record<AiAvatarMode, ReadonlySet<string>>
> = Object.freeze({
  live2d: immutableSet(["live2d-cubism3"]),
  vrm3d: immutableSet(["vrm0", "vrm1"]),
  desktopPet: immutableSet(["codex-pet-v2"]),
});

export function managedAvatarModelId(packageId: string): string {
  if (!MANAGED_PACKAGE_ID.test(packageId)) {
    throw new Error("ai_avatar.model_id_invalid");
  }
  return `${MANAGED_MODEL_ID_PREFIX}${packageId}`;
}

export function managedAvatarPackageId(modelId: unknown): string | null {
  if (
    typeof modelId !== "string" ||
    !modelId.startsWith(MANAGED_MODEL_ID_PREFIX)
  ) {
    return null;
  }
  const packageId = modelId.slice(MANAGED_MODEL_ID_PREFIX.length);
  return MANAGED_PACKAGE_ID.test(packageId) ? packageId : null;
}

export function hasNativeAiAvatarModelLibrary(): boolean {
  return hasNativeAiAvatarModelLibraryRuntime();
}

export function isManagedAvatarModelSelectable(
  mode: AiAvatarMode,
  format: string,
  runtimeReady: boolean,
): boolean {
  return (
    runtimeReady && AI_AVATAR_MANAGED_MODEL_RUNTIME_FORMATS[mode].has(format)
  );
}

export async function probeAiAvatarModelLibrary(): Promise<AiAvatarModelLibraryStatus> {
  if (!hasNativeAiAvatarModelLibrary()) {
    return {
      schemaVersion: AI_AVATAR_MODEL_LIBRARY_SCHEMA_VERSION,
      available: false,
      modes: [],
    };
  }
  const status =
    await readAiAvatarModelLibraryStatus<AiAvatarModelLibraryStatus>();
  if (
    status.schemaVersion !== AI_AVATAR_MODEL_LIBRARY_SCHEMA_VERSION ||
    status.available !== true
  ) {
    throw new Error("ai_avatar.model_library_protocol_invalid");
  }
  return status;
}

export async function openAiAvatarModelDirectory(
  mode: AiAvatarMode,
): Promise<void> {
  if (!hasNativeAiAvatarModelLibrary()) {
    throw new Error("ai_avatar.model_library_native_required");
  }
  await openAiAvatarModelLibraryDirectory(mode);
}

async function scanAiAvatarModelLibrary(
  mode: AiAvatarMode,
  preferRecent: boolean,
): Promise<AiAvatarModelScanResult> {
  if (!hasNativeAiAvatarModelLibrary()) {
    throw new Error("ai_avatar.model_library_native_required");
  }
  const cached = scanCache.get(mode);
  if (preferRecent && cached !== undefined && cached.expiresAt > Date.now()) {
    return cached.result;
  }
  const pending = scanInFlight.get(mode);
  if (pending !== undefined) return pending;

  const scan = refreshAiAvatarModelLibraryRuntime<AiAvatarModelScanResult>(mode)
    .then((result) => {
      if (
        result.schemaVersion !== AI_AVATAR_MODEL_LIBRARY_SCHEMA_VERSION ||
        result.mode !== mode ||
        !Array.isArray(result.models) ||
        !Array.isArray(result.rejected)
      ) {
        throw new Error("ai_avatar.model_library_protocol_invalid");
      }
      scanCache.set(mode, {
        result,
        expiresAt: Date.now() + AUTO_SCAN_CACHE_MS,
      });
      return result;
    })
    .finally(() => {
      if (scanInFlight.get(mode) === scan) scanInFlight.delete(mode);
    });
  scanInFlight.set(mode, scan);
  return scan;
}

/** Reuses a recent result when a settings panel remounts during mode changes. */
export function loadAiAvatarModelLibrary(
  mode: AiAvatarMode,
): Promise<AiAvatarModelScanResult> {
  return scanAiAvatarModelLibrary(mode, true);
}

/** Explicit refresh bypasses the short cache but still joins an active scan. */
export function refreshAiAvatarModelLibrary(
  mode: AiAvatarMode,
): Promise<AiAvatarModelScanResult> {
  return scanAiAvatarModelLibrary(mode, false);
}

export async function resolveManagedAvatarModelRuntime(
  mode: AiAvatarMode,
  modelId: string,
): Promise<AiAvatarManagedModelRuntimeResource> {
  if (!hasNativeAiAvatarModelLibrary()) {
    throw new Error("ai_avatar.model_library_native_required");
  }
  const packageId = managedAvatarPackageId(modelId);
  if (packageId === null) throw new Error("ai_avatar.model_id_invalid");
  const resource =
    await resolveAiAvatarModelLibraryResource<AiAvatarManagedModelRuntimeResource>(
      mode,
      packageId,
    );
  if (
    resource.schemaVersion !== AI_AVATAR_MODEL_LIBRARY_SCHEMA_VERSION ||
    resource.mode !== mode ||
    resource.id !== packageId ||
    typeof resource.format !== "string" ||
    typeof resource.entryFile !== "string" ||
    typeof resource.entryUrl !== "string" ||
    !isManagedAvatarModelSelectable(mode, resource.format, true)
  ) {
    throw new Error("ai_avatar.model_runtime_protocol_invalid");
  }
  return resource;
}
