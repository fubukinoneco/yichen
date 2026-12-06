import type { Live2dWindowInputRegion } from "./contracts.js";
import {
  LIVE2D_BASE_VIEWPORT_HEIGHT,
  LIVE2D_BASE_VIEWPORT_WIDTH,
} from "./layout.js";
// Managed models do not share a fixed clipping rectangle.
export const LIVE2D_WINDOW_INPUT_REGION: Live2dWindowInputRegion = Object.freeze({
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
