import type { Live2dBubbleGeometry } from "./contracts.js";

export type Live2dBubbleResizeEdge =
  | "north"
  | "northEast"
  | "east"
  | "southEast"
  | "south"
  | "southWest"
  | "west"
  | "northWest";

const MIN_REPLY_BUBBLE_WIDTH = 220;
const MIN_REPLY_BUBBLE_HEIGHT = 100;
const MAX_REPLY_BUBBLE_WIDTH = 2_400;
const MAX_REPLY_BUBBLE_HEIGHT = 1_600;

export function resizeLive2dBubbleGeometry(
  geometry: Live2dBubbleGeometry,
  edge: Live2dBubbleResizeEdge,
  deltaX: number,
  deltaY: number,
): Live2dBubbleGeometry {
  const changesWest = edge === "west" || edge.endsWith("West");
  const changesEast = edge === "east" || edge.endsWith("East");
  const changesNorth = edge === "north" || edge.startsWith("north");
  const changesSouth = edge === "south" || edge.startsWith("south");
  const right = geometry.x + geometry.width;
  const bottom = geometry.y + geometry.height;
  const width = Math.round(
    Math.max(
      MIN_REPLY_BUBBLE_WIDTH,
      Math.min(
        MAX_REPLY_BUBBLE_WIDTH,
        geometry.width + (changesEast ? deltaX : changesWest ? -deltaX : 0),
      ),
    ),
  );
  const height = Math.round(
    Math.max(
      MIN_REPLY_BUBBLE_HEIGHT,
      Math.min(
        MAX_REPLY_BUBBLE_HEIGHT,
        geometry.height + (changesSouth ? deltaY : changesNorth ? -deltaY : 0),
      ),
    ),
  );
  return {
    x: changesWest ? right - width : geometry.x,
    y: changesNorth ? bottom - height : geometry.y,
    width,
    height,
  };
}
