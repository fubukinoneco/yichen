import type { Live2dModelId, Live2dWindowInputRegion } from "./contracts.js";
import {
  LIVE2D_BASE_VIEWPORT_HEIGHT,
  LIVE2D_BASE_VIEWPORT_WIDTH,
} from "./layout.js";
import { DEFAULT_LIVE2D_MODEL_ID, findLive2dModel } from "./model-catalog.js";

export type Live2dModelSurfaceStatus = "loading" | "ready" | "failed";

const FULL_INPUT_REGION: Live2dWindowInputRegion = Object.freeze({
  surface_width: LIVE2D_BASE_VIEWPORT_WIDTH,
  surface_height: LIVE2D_BASE_VIEWPORT_HEIGHT,
  visible_rects: Object.freeze([
    Object.freeze({
      x: 0,
      y: 0,
      width: LIVE2D_BASE_VIEWPORT_WIDTH,
      height: LIVE2D_BASE_VIEWPORT_HEIGHT,
    }),
  ]),
});

/**
 * Conservative Hiyori motion envelope in the 440x640 reference viewport.
 * Overlapping horizontal bands preserve animated hair, arms and feet without
 * paying for per-frame WebGL readback or native region reconstruction.
 */
const MODEL_INPUT_REGION: Live2dWindowInputRegion = Object.freeze({
  surface_width: LIVE2D_BASE_VIEWPORT_WIDTH,
  surface_height: LIVE2D_BASE_VIEWPORT_HEIGHT,
  visible_rects: Object.freeze([
    Object.freeze({ x: 128, y: 52, width: 184, height: 82 }),
    Object.freeze({ x: 102, y: 116, width: 236, height: 122 }),
    Object.freeze({ x: 78, y: 216, width: 284, height: 92 }),
    Object.freeze({ x: 52, y: 286, width: 336, height: 150 }),
    Object.freeze({ x: 88, y: 416, width: 264, height: 78 }),
    Object.freeze({ x: 120, y: 476, width: 200, height: 70 }),
    Object.freeze({ x: 132, y: 528, width: 176, height: 82 }),
    Object.freeze({ x: 116, y: 592, width: 208, height: 48 }),
  ]),
});

export function live2dWindowNeedsFullInputRegion(
  status: Live2dModelSurfaceStatus,
  contextMenuOpen: boolean,
  quickSettingsOpen: boolean,
): boolean {
  return status !== "ready" || contextMenuOpen || quickSettingsOpen;
}

export function resolveLive2dWindowInputRegion(
  fullSurface: boolean,
  modelId: Live2dModelId = DEFAULT_LIVE2D_MODEL_ID,
): Live2dWindowInputRegion {
  if (fullSurface) return FULL_INPUT_REGION;
  return findLive2dModel(modelId)?.inputRegionProfile === "hiyori-v1"
    ? MODEL_INPUT_REGION
    : FULL_INPUT_REGION;
}
