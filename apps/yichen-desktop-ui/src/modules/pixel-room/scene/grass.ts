export const GRASS_TILE_SIZE = 32;
export const GRASS_PALETTE = {
  base: "#8eb878",
  shade: "#86b071",
  light: "#97bf80",
} as const;

export interface GrassMark {
  x: number;
  y: number;
  width: number;
  color: "shade" | "light";
}

const variants: readonly (readonly GrassMark[])[] = [
  [{ x: 6, y: 12, width: 3, color: "shade" }],
  [{ x: 20, y: 23, width: 3, color: "light" }],
  [{ x: 22, y: 7, width: 4, color: "shade" }],
  [{ x: 10, y: 22, width: 3, color: "light" }],
  [
    { x: 8, y: 8, width: 3, color: "light" },
    { x: 24, y: 25, width: 3, color: "shade" },
  ],
  [{ x: 6, y: 24, width: 4, color: "shade" }],
  [{ x: 23, y: 18, width: 3, color: "light" }],
  [
    { x: 18, y: 7, width: 3, color: "shade" },
    { x: 7, y: 23, width: 3, color: "light" },
  ],
];

export function grassMarksFor(
  tileX: number,
  tileY: number,
): readonly GrassMark[] {
  const hash = Math.imul(tileX, 73856093) ^ Math.imul(tileY, 19349663);
  return variants[(hash ^ (hash >>> 11)) & 7]!;
}

// A continuous lawn, not raised encounter grass: almost all pixels remain the same quiet green.
export function drawGrassGround(
  context: Pick<CanvasRenderingContext2D, "fillStyle" | "fillRect">,
  tileX: number,
  tileY: number,
): void {
  const left = tileX * GRASS_TILE_SIZE;
  const top = tileY * GRASS_TILE_SIZE;
  context.fillStyle = GRASS_PALETTE.base;
  context.fillRect(left, top, GRASS_TILE_SIZE, GRASS_TILE_SIZE);
  for (const mark of grassMarksFor(tileX, tileY)) {
    context.fillStyle = GRASS_PALETTE[mark.color];
    context.fillRect(left + mark.x, top + mark.y, mark.width, 1);
    context.fillRect(left + mark.x + 1, top + mark.y - 1, 1, 1);
  }
}
