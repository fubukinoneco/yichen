import type { TileBounds } from "./spatial.js";
import { WALL_HEIGHT } from "./spatial.js";
import type { Point, RoomMap } from "./types.js";

export const WALL_NEIGHBORS = { north: 1, east: 2, south: 4, west: 8 } as const;
export const WALL_DIAGONALS = {
  northWest: 1,
  northEast: 2,
  southEast: 4,
  southWest: 8,
} as const;
export type WallShape =
  | "isolated"
  | "end-north"
  | "end-east"
  | "end-south"
  | "end-west"
  | "horizontal"
  | "vertical"
  | "corner-ne"
  | "corner-se"
  | "corner-sw"
  | "corner-nw"
  | "tee-north"
  | "tee-east"
  | "tee-south"
  | "tee-west"
  | "cross";
export type WallCorner = keyof typeof WALL_DIAGONALS;
export interface WallFaceEdges {
  west: boolean[];
  east: boolean[];
}

export interface WallCell extends Point {
  mask: number;
  diagonalMask: number;
  shape: WallShape;
  wallHeight: number;
  renderY: number;
  renderHeight: number;
  faceHeight: number;
  faceEdges: WallFaceEdges;
  trims: { north: boolean; east: boolean; south: boolean; west: boolean };
  innerCorners: WallCorner[];
}

const shapes: readonly WallShape[] = [
  "isolated",
  "end-north",
  "end-east",
  "corner-ne",
  "end-south",
  "vertical",
  "corner-se",
  "tee-east",
  "end-west",
  "corner-nw",
  "horizontal",
  "tee-north",
  "corner-sw",
  "tee-west",
  "tee-south",
  "cross",
];

const corners: readonly {
  name: WallCorner;
  sides: number;
  diagonal: number;
}[] = [
  {
    name: "northWest",
    sides: WALL_NEIGHBORS.north | WALL_NEIGHBORS.west,
    diagonal: WALL_DIAGONALS.northWest,
  },
  {
    name: "northEast",
    sides: WALL_NEIGHBORS.north | WALL_NEIGHBORS.east,
    diagonal: WALL_DIAGONALS.northEast,
  },
  {
    name: "southEast",
    sides: WALL_NEIGHBORS.south | WALL_NEIGHBORS.east,
    diagonal: WALL_DIAGONALS.southEast,
  },
  {
    name: "southWest",
    sides: WALL_NEIGHBORS.south | WALL_NEIGHBORS.west,
    diagonal: WALL_DIAGONALS.southWest,
  },
];

export function wallShape(mask: number): WallShape {
  return shapes[mask & 15]!;
}

export function normalizeWallDiagonals(
  mask: number,
  diagonalMask: number,
): number {
  let result = 0;
  for (const corner of corners) {
    if (
      (mask & corner.sides) === corner.sides &&
      diagonalMask & corner.diagonal
    )
      result |= corner.diagonal;
  }
  return result;
}

function isWall(map: RoomMap, x: number, y: number): boolean {
  return (
    x >= 0 &&
    y >= 0 &&
    x < map.width &&
    y < map.height &&
    map.tiles[y * map.width + x] === "wall"
  );
}

export function projectedWallCoversRow(
  map: RoomMap,
  x: number,
  renderY: number,
): boolean {
  const height = map.wallHeight ?? WALL_HEIGHT;
  for (let groundY = renderY; groundY < renderY + height; groundY++) {
    if (
      isWall(map, x, groundY) &&
      (groundY === renderY + height - 1 || !isWall(map, x, groundY + 1))
    )
      return true;
  }
  return false;
}

export function wallAt(map: RoomMap, x: number, y: number): WallCell | null {
  if (!isWall(map, x, y)) return null;
  const n = WALL_NEIGHBORS;
  const d = WALL_DIAGONALS;
  const mask =
    (isWall(map, x, y - 1) ? n.north : 0) |
    (isWall(map, x + 1, y) ? n.east : 0) |
    (isWall(map, x, y + 1) ? n.south : 0) |
    (isWall(map, x - 1, y) ? n.west : 0);
  const diagonalMask = normalizeWallDiagonals(
    mask,
    (isWall(map, x - 1, y - 1) ? d.northWest : 0) |
      (isWall(map, x + 1, y - 1) ? d.northEast : 0) |
      (isWall(map, x + 1, y + 1) ? d.southEast : 0) |
      (isWall(map, x - 1, y + 1) ? d.southWest : 0),
  );
  const wallHeight = map.wallHeight ?? WALL_HEIGHT;
  const renderY = y + 1 - wallHeight;
  const faceHeight = mask & n.south ? 0 : wallHeight - 1;
  const faceEdges: WallFaceEdges = { west: [], east: [] };
  for (let row = 0; row < faceHeight; row++) {
    const faceY = renderY + 1 + row;
    faceEdges.west.push(!projectedWallCoversRow(map, x - 1, faceY));
    faceEdges.east.push(!projectedWallCoversRow(map, x + 1, faceY));
  }
  return {
    x,
    y,
    mask,
    diagonalMask,
    shape: wallShape(mask),
    wallHeight,
    renderY,
    faceHeight,
    faceEdges,
    // The top surface continues down a run; only its south boundary has an extruded face.
    renderHeight: 1 + faceHeight,
    trims: {
      north: !(mask & n.north),
      east: !(mask & n.east),
      south: !(mask & n.south),
      west: !(mask & n.west),
    },
    innerCorners: corners
      .filter(
        (corner) =>
          (mask & corner.sides) === corner.sides &&
          !(diagonalMask & corner.diagonal),
      )
      .map((corner) => corner.name),
  };
}

export function wallPixelSurfaces(
  cell: Pick<WallCell, "faceHeight">,
  cellSize = 32,
): { cap: TileBounds; face: TileBounds | null } {
  return {
    cap: { x: 0, y: 0, width: cellSize, height: cellSize },
    face:
      cell.faceHeight > 0
        ? {
            x: 0,
            y: cellSize,
            width: cellSize,
            height: cell.faceHeight * cellSize,
          }
        : null,
  };
}

export function wallCells(map: RoomMap): WallCell[] {
  const result: WallCell[] = [];
  for (let y = 0; y < map.height; y++)
    for (let x = 0; x < map.width; x++) {
      const cell = wallAt(map, x, y);
      if (cell) result.push(cell);
    }
  return result;
}

export function wallTopologyKey(map: RoomMap): string {
  return `${map.width}:${map.height}:${map.wallHeight ?? WALL_HEIGHT}:${map.tiles.map((kind) => (kind === "wall" ? "1" : "0")).join("")}`;
}

export function wallVariantKey(
  cell: Pick<WallCell, "wallHeight" | "mask" | "diagonalMask"> & {
    faceEdges?: WallFaceEdges | undefined;
  },
): string {
  const profile = cell.faceEdges
    ? `:${cell.faceEdges.west.map((edge) => (edge ? "1" : "0")).join("")}/${cell.faceEdges.east.map((edge) => (edge ? "1" : "0")).join("")}`
    : "";
  return `${cell.wallHeight}:${cell.mask & 15}:${normalizeWallDiagonals(cell.mask, cell.diagonalMask)}${profile}`;
}

export function wallAttachmentDepth(
  map: RoomMap,
  ground: TileBounds,
  visual: TileBounds,
): number {
  let depth = ground.y + ground.height;
  const wallHeight = map.wallHeight ?? WALL_HEIGHT;
  for (
    let x = Math.floor(ground.x);
    x < Math.ceil(ground.x + ground.width);
    x++
  ) {
    if (x + 1 <= visual.x || x >= visual.x + visual.width) continue;
    const visitedEnds = new Set<number>();
    for (
      let anchorY = Math.floor(ground.y);
      anchorY < Math.ceil(ground.y + ground.height);
      anchorY++
    ) {
      if (!isWall(map, x, anchorY)) continue;
      let end = anchorY;
      while (isWall(map, x, end + 1)) end++;
      if (visitedEnds.has(end)) continue;
      visitedEnds.add(end);
      let start = anchorY;
      while (isWall(map, x, start - 1)) start--;
      // Follow only the supporting uninterrupted column, never a separate foreground wall.
      const lastOverlapping = Math.min(
        end,
        Math.ceil(visual.y + visual.height + wallHeight - 1) - 1,
      );
      const cell =
        lastOverlapping >= start ? wallAt(map, x, lastOverlapping) : null;
      if (cell && cell.renderY + cell.renderHeight > visual.y)
        depth = Math.max(depth, cell.y + 1);
    }
  }
  return depth;
}
