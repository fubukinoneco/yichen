import { managedAvatarPackageId } from "../ai-avatar/model-library.js";
import type { Live2dModelId, Live2dMotionGroup } from "./contracts.js";

export type Live2dModelCatalogEntry = Readonly<{
  id: Live2dModelId;
  displayName: string;
  selectable: boolean;
  mocVersion: number;
  modelPath: string | null;
  motionGroups: readonly Live2dMotionGroup[];
  inputRegionProfile: "hiyori-v1" | null;
  unavailableReason: string | null;
}>;

export const DEFAULT_LIVE2D_MODEL_ID: Live2dModelId = "hiyori";
export const LIVE2D_CORE_VERSION = "6.0.1";
export const LIVE2D_CORE_MAX_MOC_VERSION = 6;

export const HIYORI_MOTION_GROUPS = Object.freeze([
  "Idle",
  "TapBody",
] as const satisfies readonly Live2dMotionGroup[]);

export const HIYORI_MOTION_GROUP_COUNTS = Object.freeze({
  Idle: 9,
  TapBody: 1,
} satisfies Readonly<Record<Live2dMotionGroup, number>>);

export const LIVE2D_MODEL_CATALOG: readonly Live2dModelCatalogEntry[] =
  Object.freeze([
    Object.freeze({
      id: "hiyori",
      displayName: "桃濑日和",
      selectable: true,
      mocVersion: 3,
      modelPath: "live2d/vendor/hiyori/Hiyori.model3.json",
      motionGroups: HIYORI_MOTION_GROUPS,
      inputRegionProfile: "hiyori-v1",
      unavailableReason: null,
    }),
  ]);

export function findLive2dModel(
  value: unknown,
): Live2dModelCatalogEntry | undefined {
  return LIVE2D_MODEL_CATALOG.find((entry) => entry.id === value);
}

export function normalizeLive2dModelId(value: unknown): Live2dModelId {
  const model = findLive2dModel(value);
  if (model?.selectable === true) return model.id;
  return managedAvatarPackageId(value) === null
    ? DEFAULT_LIVE2D_MODEL_ID
    : String(value);
}

export function resolveLive2dRuntimeModel(
  value: unknown,
  runtimeModelPath: string | null = null,
): Live2dModelCatalogEntry & Readonly<{ modelPath: string }> {
  const selected = findLive2dModel(value);
  const managedPackageId = managedAvatarPackageId(value);
  if (managedPackageId !== null) {
    if (
      runtimeModelPath === null ||
      runtimeModelPath.length > 4_096 ||
      !/^(?:https?:\/\/yichen-avatar\.localhost\/|yichen-avatar:\/\/localhost\/)/.test(
        runtimeModelPath,
      )
    ) {
      throw new Error("live2d.managed_model_path_unavailable");
    }
    return {
      id: String(value),
      displayName: managedPackageId,
      selectable: true,
      mocVersion: 3,
      modelPath: runtimeModelPath,
      motionGroups: [],
      inputRegionProfile: null,
      unavailableReason: null,
    };
  }
  const fallback = findLive2dModel(DEFAULT_LIVE2D_MODEL_ID);
  const model = selected?.selectable === true ? selected : fallback;
  if (model?.selectable !== true || model.modelPath === null) {
    throw new Error("live2d.model_catalog_invalid");
  }
  return model as Live2dModelCatalogEntry & Readonly<{ modelPath: string }>;
}
