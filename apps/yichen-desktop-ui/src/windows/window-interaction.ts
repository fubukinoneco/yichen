import type { WindowRect } from "./window-state.js";

export type ResizeDirection = "n" | "ne" | "e" | "se" | "s" | "sw" | "w" | "nw";

export const resizeDirections: ReadonlyArray<ResizeDirection> = [
  "n",
  "ne",
  "e",
  "se",
  "s",
  "sw",
  "w",
  "nw",
];

export function resizeRect(
  start: WindowRect,
  direction: ResizeDirection,
  deltaX: number,
  deltaY: number,
  minWidth: number,
  minHeight: number,
  viewportWidth: number,
  viewportHeight: number,
): WindowRect {
  let { x, y, width, height } = start;
  if (direction.includes("e")) {
    width = clamp(start.width + deltaX, minWidth, viewportWidth - start.x);
  }
  if (direction.includes("s")) {
    height = clamp(start.height + deltaY, minHeight, viewportHeight - start.y);
  }
  if (direction.includes("w")) {
    width = clamp(start.width - deltaX, minWidth, start.x + start.width);
    x = start.x + start.width - width;
  }
  if (direction.includes("n")) {
    height = clamp(start.height - deltaY, minHeight, start.y + start.height);
    y = start.y + start.height - height;
  }
  return { x, y, width, height };
}

function clamp(value: number, minimum: number, maximum: number): number {
  return Math.min(
    Math.max(Math.round(value), minimum),
    Math.max(minimum, maximum),
  );
}
