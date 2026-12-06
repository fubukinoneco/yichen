import { managedAvatarPackageId } from "../ai-avatar/model-library.js";
import type { Live2dModelId, Live2dMotionGroup } from "./contracts.js";

// The old value remains in saved settings. It no longer resolves to an asset.
export const DEFAULT_LIVE2D_MODEL_ID: Live2dModelId = "hiyori";
export const INSTALLED_HIYORI_MODEL_ID = "managed.hiyori";

// Keep the saved activity mapping and native motion command indices stable.
export const HIYORI_MOTION_GROUPS = Object.freeze([
  "Idle",
  "TapBody",
] as const satisfies readonly Live2dMotionGroup[]);

export const HIYORI_MOTION_GROUP_COUNTS = Object.freeze({
  Idle: 9,
  TapBody: 1,
} satisfies Readonly<Record<Live2dMotionGroup, number>>);

const HIYORI_LEGACY_MOTION_NUMBERS: Readonly<Record<Live2dMotionGroup, readonly string[]>> = {
  Idle: ["01", "02", "03", "05", "06", "07", "08", "09", "10"],
  TapBody: ["04"],
};

export function legacyHiyoriMotionFile(group: Live2dMotionGroup, index: number): string | null {
  const number = HIYORI_LEGACY_MOTION_NUMBERS[group][index];
  return number === undefined ? null : `hiyori_m${number}.motion3.json`;
}

export function normalizeLive2dModelId(value: unknown): Live2dModelId {
  return managedAvatarPackageId(value) === null
    ? DEFAULT_LIVE2D_MODEL_ID
    : String(value);
}

export function resolveLive2dRuntimeModel(
  value: unknown,
  runtimeModelPath: string | null = null,
): Readonly<{ modelId: string; modelPath: string }> {
  const id = managedAvatarPackageId(value);
  if (id === null) throw new Error("live2d.model_selection_required");
  if (
    runtimeModelPath === null ||
    runtimeModelPath.length > 4_096 ||
    !/^(?:http:\/\/yichen-avatar\.localhost\/|yichen-avatar:\/\/localhost\/)live2d\//u.test(
      runtimeModelPath,
    )
  ) {
    throw new Error("live2d.managed_model_path_unavailable");
  }
  const url = new URL(runtimeModelPath);
  const segments = url.pathname.split("/").slice(2).map(decodeURIComponent);
  if (
    url.search || url.hash || segments.length < 2 || segments[0] !== id ||
    !segments.at(-1)?.toLowerCase().endsWith(".model3.json")
  ) {
    throw new Error("live2d.managed_model_path_unavailable");
  }
  return { modelId: String(value), modelPath: runtimeModelPath };
}

export function isInstalledHiyoriEntry(path: string): boolean {
  try {
    const entry = decodeURIComponent(path.split(/[\\/]/u).at(-1) ?? "");
    return /^hiyori_pro_t11\.model3\.json$/iu.test(entry);
  } catch {
    return false;
  }
}
