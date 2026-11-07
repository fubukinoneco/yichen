import { effectiveFurnitureDefinition } from "./furniture-actions.js";
import type {
  Actor,
  ActorActionId,
  Direction,
  Furniture,
  FurnitureCell,
  FurnitureDefinition,
  Point,
  RoomMap,
  SceneDocument,
} from "./types.js";
import { actionUsePoints, furniturePointPosition } from "./use-points.js";

export const WALL_HEIGHT = 3;
export interface TileBounds extends Point {
  width: number;
  height: number;
}

export function orientedDefinition(
  definition: FurnitureDefinition,
  direction: Direction = "down",
): FurnitureDefinition {
  if (direction === "down") return definition;
  const { width, height } = definition;
  const turn = ({ x, y }: Point): Point =>
    direction === "up"
      ? { x: width - 1 - x, y: height - 1 - y }
      : direction === "left"
        ? { x: height - 1 - y, y: x }
        : { x: y, y: width - 1 - x };
  const turnedHeight = direction === "up" ? height : width;
  return {
    ...definition,
    width: direction === "up" ? width : height,
    height: turnedHeight,
    renderHeight: turnedHeight + (definition.renderHeight ?? height) - height,
    cellRules: furnitureCells(definition).map((cell) => ({
      ...cell,
      ...turn(cell),
    })),
  };
}

export function furnitureCells(
  definition: FurnitureDefinition,
): FurnitureCell[] {
  const explicit =
    definition.cellRules &&
    new Map(definition.cellRules.map((cell) => [`${cell.x},${cell.y}`, cell]));
  const result: FurnitureCell[] = [];
  for (let y = 0; y < definition.height; y++)
    for (let x = 0; x < definition.width; x++) {
      const cell = explicit?.get(`${x},${y}`);
      result.push({
        x,
        y,
        blocked:
          definition.layer !== "floor" &&
          definition.layer !== "wall" &&
          (explicit ? Boolean(cell?.blocked) : definition.blocking),
        interactive: explicit
          ? Boolean(cell?.interactive)
          : definition.actions.length > 0,
      });
    }
  return result;
}

export function groundCells(
  furniture: Furniture,
  definition: FurnitureDefinition,
): FurnitureCell[] {
  return furnitureCells(
    orientedDefinition(
      effectiveFurnitureDefinition(furniture, definition),
      furniture.direction,
    ),
  ).map((cell) => ({
    ...cell,
    x: furniture.x + cell.x,
    y: furniture.y + cell.y,
  }));
}

export function connectedFurnitureCells(
  document: SceneDocument,
  map: RoomMap,
  furniture: Furniture,
  from: Point,
): Point[] {
  const definitions = new Map(
    document.definitions.map((definition) => [definition.id, definition]),
  );
  const definition = definitions.get(furniture.definitionId);
  if (!definition) return [];
  const blocked = new Set<string>();
  for (const other of map.furniture) {
    if (other.id === furniture.id) continue;
    const otherDefinition = definitions.get(other.definitionId);
    if (!otherDefinition) return [];
    for (const cell of groundCells(other, otherDefinition))
      if (cell.blocked) blocked.add(`${cell.x},${cell.y}`);
  }
  const cells = new Map(
    groundCells(furniture, definition)
      .filter(
        (cell) =>
          (cell.blocked || cell.interactive) &&
          cell.x >= 0 &&
          cell.x < map.width &&
          cell.y >= 0 &&
          cell.y < map.height &&
          Boolean(map.tiles[cell.y * map.width + cell.x]) &&
          map.tiles[cell.y * map.width + cell.x] !== "wall" &&
          map.tiles[cell.y * map.width + cell.x] !== "water" &&
          !blocked.has(`${cell.x},${cell.y}`),
      )
      .map((cell) => [`${cell.x},${cell.y}`, { x: cell.x, y: cell.y }]),
  );
  const start = cells.get(`${from.x},${from.y}`);
  if (!start) return [];
  const result = [start],
    visited = new Set([`${start.x},${start.y}`]);
  for (let index = 0; index < result.length; index++) {
    const cell = result[index]!;
    for (const point of [
      { x: cell.x - 1, y: cell.y },
      { x: cell.x + 1, y: cell.y },
      { x: cell.x, y: cell.y - 1 },
      { x: cell.x, y: cell.y + 1 },
    ]) {
      const key = `${point.x},${point.y}`,
        next = cells.get(key);
      if (next && !visited.has(key)) {
        visited.add(key);
        result.push(next);
      }
    }
  }
  return result;
}

export function visualBounds(
  furniture: Pick<Furniture, "x" | "y" | "direction">,
  definition: FurnitureDefinition,
): TileBounds {
  const layout = orientedDefinition(definition, furniture.direction);
  const height = layout.renderHeight ?? layout.height;
  return {
    x: furniture.x,
    y: furniture.y + layout.height - height,
    width: layout.width,
    height,
  };
}

export function seatSlots(
  definition: FurnitureDefinition,
  action: ActorActionId = "sit",
): Point[] {
  const configured = definition.actions.find(
    (item) =>
      item.characterAction === action ||
      (action === "sit" && item.characterAction === "work-seated"),
  );
  if (!configured) return [];
  const origin = { x: 0, y: 0, direction: "down" as const };
  return actionUsePoints(definition, configured).flatMap((point) => {
    const position = furniturePointGroundPosition(origin, definition, point.id);
    return position ? [position] : [];
  });
}

export function furniturePointWorldPosition(
  furniture: Pick<Furniture, "x" | "y" | "direction">,
  definition: FurnitureDefinition,
  pointId: string,
): Point | undefined {
  const point = furniturePointPosition(
    definition,
    pointId,
    furniture.direction,
  );
  if (!point) return undefined;
  const bounds = visualBounds(furniture, definition);
  return {
    x: bounds.x + point.x * bounds.width,
    y: bounds.y + point.y * bounds.height,
  };
}

export function furniturePointGroundPosition(
  furniture: Pick<Furniture, "x" | "y" | "direction">,
  definition: FurnitureDefinition,
  pointId: string,
): Point | undefined {
  const point = furniturePointPosition(
    definition,
    pointId,
    furniture.direction,
  );
  if (!point) return undefined;
  const layout = orientedDefinition(definition, furniture.direction);
  // Image pixels above the footprint never create collision or extra logical ground cells.
  const projected = {
    x: Math.min(
      layout.width - 1,
      Math.max(0, Math.floor(point.x * layout.width)),
    ),
    y: Math.min(
      layout.height - 1,
      Math.max(
        0,
        Math.floor(
          point.y * (layout.renderHeight ?? layout.height) -
            ((layout.renderHeight ?? layout.height) - layout.height),
        ),
      ),
    ),
  };
  const cells = furnitureCells(layout).filter(
    (cell) => cell.blocked || cell.interactive,
  );
  const cell = cells.sort(
    (a, b) =>
      Math.abs(a.x - projected.x) +
        Math.abs(a.y - projected.y) -
        Math.abs(b.x - projected.x) -
        Math.abs(b.y - projected.y) ||
      a.y - b.y ||
      a.x - b.x,
  )[0];
  return cell
    ? { x: furniture.x + cell.x, y: furniture.y + cell.y }
    : undefined;
}

export function wallSegments(map: RoomMap): TileBounds[] {
  const segments: TileBounds[] = [];
  for (let y = 0; y < map.height; y++) {
    let x = 0;
    while (x < map.width) {
      if (map.tiles[y * map.width + x] !== "wall") {
        x++;
        continue;
      }
      const start = x;
      while (x < map.width && map.tiles[y * map.width + x] === "wall") x++;
      segments.push({
        x: start,
        y,
        width: x - start,
        height: map.wallHeight ?? WALL_HEIGHT,
      });
    }
  }
  return segments;
}

export function occludesActor(
  bounds: TileBounds,
  footY: number,
  actor: Actor,
  spriteHeightTiles: number,
): boolean {
  const foot = actor.position.y + 1;
  if (actor.mapId === "" || footY <= foot) return false;
  const halfWidth = Math.min(0.5, spriteHeightTiles / 2);
  const centre = actor.position.x + 0.5;
  return (
    bounds.x < centre + halfWidth &&
    bounds.x + bounds.width > centre - halfWidth &&
    bounds.y < foot &&
    bounds.y + bounds.height > foot - spriteHeightTiles
  );
}

export interface FurnitureOcclusionTarget {
  bounds: TileBounds;
  footY: number;
}

export function furnitureOcclusionTarget(
  furniture: Furniture,
  definition: FurnitureDefinition,
): FurnitureOcclusionTarget | null {
  if (definition.layer === "floor" || definition.layer === "wall") return null;
  const bounds = visualBounds(furniture, definition);
  // The bottom-aligned canvas ends at the rotated ground footprint's actual front edge.
  return { bounds, footY: bounds.y + bounds.height };
}

export function occludesFurniture(
  bounds: TileBounds,
  footY: number,
  target: FurnitureOcclusionTarget,
): boolean {
  const image = target.bounds;
  return (
    footY > target.footY &&
    bounds.x < image.x + image.width &&
    bounds.x + bounds.width > image.x &&
    bounds.y < image.y + image.height &&
    bounds.y + bounds.height > image.y
  );
}
