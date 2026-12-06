import { effectiveFurnitureDefinition } from "./furniture-actions.js";
import { furnitureCells, groundCells, orientedDefinition } from "./spatial.js";
import type {
  Direction,
  Furniture,
  FurnitureDefinition,
  Point,
  RoomMap,
  SceneDocument,
  TileKind,
} from "./types.js";

export type ScenePathfinder = (
  document: SceneDocument,
  map: RoomMap,
  start: Point,
  end: Point,
) => Point[] | null;
const TILES: readonly TileKind[] = [
  "grass",
  "wood",
  "stone",
  "wall",
  "water",
  "flower",
  "sand",
];

export function definitionFor(
  document: SceneDocument,
  furniture: Furniture,
): FurnitureDefinition | undefined {
  const definition = document.definitions.find(
    (definition) => definition.id === furniture.definitionId,
  );
  return definition && effectiveFurnitureDefinition(furniture, definition);
}

export function inside(map: RoomMap, point: Point): boolean {
  return (
    Number.isInteger(point.x) &&
    Number.isInteger(point.y) &&
    point.x >= 0 &&
    point.y >= 0 &&
    point.x < map.width &&
    point.y < map.height
  );
}

function covers(
  furniture: Furniture,
  definition: FurnitureDefinition,
  point: Point,
): boolean {
  const layout = orientedDefinition(definition, furniture.direction);
  return (
    point.x >= furniture.x &&
    point.y >= furniture.y &&
    point.x < furniture.x + layout.width &&
    point.y < furniture.y + layout.height
  );
}

export function furnitureAt(
  document: SceneDocument,
  map: RoomMap,
  point: Point,
  mode: "interactive" | "footprint" | "solid" = "interactive",
  layer?: FurnitureDefinition["layer"],
): Furniture | undefined {
  const priority = { floor: 0, wall: 1, object: 2 };
  return [...map.furniture]
    .reverse()
    .sort(
      (a, b) =>
        priority[definitionFor(document, b)?.layer ?? "object"] -
        priority[definitionFor(document, a)?.layer ?? "object"],
    )
    .find((furniture) => {
      const definition = definitionFor(document, furniture);
      if (layer && (definition?.layer ?? "object") !== layer) return false;
      if (!definition || !covers(furniture, definition, point)) return false;
      const cell = groundCells(furniture, definition).find(
        (cell) => cell.x === point.x && cell.y === point.y,
      );
      return Boolean(
        cell &&
          (mode === "solid"
            ? cell.blocked
            : mode === "interactive"
              ? cell.interactive
              : true),
      );
    });
}

export function walkable(
  document: SceneDocument,
  map: RoomMap,
  point: Point,
): boolean {
  if (!inside(map, point)) return false;
  const tile = map.tiles[point.y * map.width + point.x];
  if (!tile || tile === "wall" || tile === "water") return false;
  return !map.furniture.some((furniture) => {
    const definition = definitionFor(document, furniture);
    return (
      !definition ||
      groundCells(furniture, definition).some(
        (cell) => cell.blocked && cell.x === point.x && cell.y === point.y,
      )
    );
  });
}

/** Routing remains owned by the formal world runtime. The renderer has no second path engine. */
export function findPath(
  document: SceneDocument,
  map: RoomMap,
  start: Point,
  end: Point,
  pathfinder?: ScenePathfinder,
): Point[] | null {
  if (!inside(map, start) || !walkable(document, map, end)) return null;
  if (start.x === end.x && start.y === end.y) return [];
  return pathfinder?.(document, map, start, end) ?? null;
}

function updateMap(
  document: SceneDocument,
  mapId: string,
  update: (map: RoomMap) => RoomMap,
): SceneDocument {
  const map = document.maps.find((item) => item.id === mapId);
  if (!map) throw new Error("这个房间不存在");
  const updated = update(map);
  return updated === map
    ? document
    : {
        ...document,
        maps: document.maps.map((item) => (item === map ? updated : item)),
      };
}

function arrivalAt(
  document: SceneDocument,
  map: RoomMap,
  point: Point,
): boolean {
  return document.maps.some((source) =>
    source.portals.some(
      (portal) =>
        portal.targetMapId === map.id &&
        portal.arrival.x === point.x &&
        portal.arrival.y === point.y,
    ),
  );
}

function reserved(
  definition: FurnitureDefinition,
  cell: { blocked: boolean; interactive: boolean },
): boolean {
  return (
    definition.layer === "floor" ||
    definition.layer === "wall" ||
    cell.blocked ||
    cell.interactive
  );
}

export function paintTile(
  document: SceneDocument,
  mapId: string,
  point: Point,
  tile: TileKind,
): SceneDocument {
  if (!TILES.includes(tile)) throw new Error("未知的地块类型");
  return updateMap(document, mapId, (map) => {
    if (!inside(map, point)) throw new Error("地块必须放在地图范围内");
    const index = point.y * map.width + point.x;
    if (map.tiles[index] === tile) return map;
    if (tile === "wall" || tile === "water") {
      if (
        map.portals.some(
          (portal) => portal.x === point.x && portal.y === point.y,
        ) ||
        arrivalAt(document, map, point)
      )
        throw new Error("门口和到达点必须保持可以行走");
      if (
        map.furniture.some((item) => {
          const definition = definitionFor(document, item);
          return (
            definition &&
            groundCells(item, definition).some(
              (cell) =>
                cell.x === point.x &&
                cell.y === point.y &&
                reserved(definition, cell),
            )
          );
        })
      )
        throw new Error("请先移走这里的家具");
    }
    if (
      tile !== "wall" &&
      map.furniture.some((item) => {
        const definition = definitionFor(document, item);
        return definition?.layer === "wall" && covers(item, definition, point);
      })
    )
      throw new Error("请先移走墙上的物件");
    const tiles = map.tiles.slice();
    tiles[index] = tile;
    return { ...map, tiles };
  });
}

export function placeFurniture(
  document: SceneDocument,
  mapId: string,
  definitionId: string,
  point: Point,
  direction: Direction = "down",
): SceneDocument {
  const original = document.definitions.find(
    (item) => item.id === definitionId,
  );
  if (!original) throw new Error("家具模板不存在");
  const definition = orientedDefinition(original, direction);
  if (definition.layer === "wall" && definition.height !== 1)
    throw new Error("墙上物件只支持正面或背面朝向");
  if (
    document.maps.reduce((total, map) => total + map.furniture.length, 0) >= 256
  )
    throw new Error("最多放置 256 件家具");
  return updateMap(document, mapId, (map) => {
    if (
      definition.layer === "wall" &&
      (definition.renderHeight ?? definition.height) > (map.wallHeight ?? 3)
    )
      throw new Error("墙上物件的图片高于墙面");
    for (const rule of furnitureCells(definition)) {
      const cell = { x: point.x + rule.x, y: point.y + rule.y };
      if (!inside(map, cell)) throw new Error("家具必须完整放在地图范围内");
      if (!reserved(definition, rule)) continue;
      const tile = map.tiles[cell.y * map.width + cell.x];
      if (
        !tile ||
        (definition.layer === "wall"
          ? tile !== "wall"
          : tile === "wall" || tile === "water")
      )
        throw new Error(
          definition.layer === "wall"
            ? "墙上物件需要挂在墙体基座上"
            : "家具不能压在墙或水面上",
        );
      if (
        map.furniture.some((item) => {
          const existing = definitionFor(document, item);
          return (
            existing &&
            (existing.layer ?? "object") === (definition.layer ?? "object") &&
            groundCells(item, existing).some(
              (other) =>
                other.x === cell.x &&
                other.y === cell.y &&
                reserved(existing, other),
            )
          );
        })
      )
        throw new Error("同一层这里已经有物件了");
      if (
        definition.layer !== "floor" &&
        (map.portals.some(
          (portal) => portal.x === cell.x && portal.y === cell.y,
        ) ||
          arrivalAt(document, map, cell))
      )
        throw new Error("请给门口和到达点留出空间");
    }
    const ids = new Set(
      document.maps.flatMap((item) =>
        item.furniture.map((furniture) => furniture.id),
      ),
    );
    let suffix = 1;
    while (ids.has(`${map.id}-${definition.id}-${suffix}`)) suffix += 1;
    return {
      ...map,
      furniture: [
        ...map.furniture,
        {
          id: `${map.id}-${definition.id}-${suffix}`,
          definitionId,
          x: point.x,
          y: point.y,
          direction,
          contents: [],
        },
      ],
    };
  });
}

export function removeFurniture(
  document: SceneDocument,
  mapId: string,
  id: string,
): SceneDocument {
  return updateMap(document, mapId, (map) => {
    const furniture = map.furniture.find((item) => item.id === id);
    if (!furniture) return map;
    const definition = definitionFor(document, furniture);
    if (
      definition &&
      map.portals.some((portal) => covers(furniture, definition, portal))
    )
      throw new Error("请先修改这个家具上的传送入口");
    return {
      ...map,
      furniture: map.furniture.filter((item) => item.id !== id),
    };
  });
}

export function safePortal(
  document: SceneDocument,
  map: RoomMap,
  point: Point,
): { map: RoomMap; position: Point } | null {
  const portal = map.portals.find(
    (item) => item.x === point.x && item.y === point.y,
  );
  if (!portal || !walkable(document, map, point)) return null;
  const target = document.maps.find((item) => item.id === portal.targetMapId);
  if (
    !target ||
    !walkable(document, target, portal.arrival) ||
    target.portals.some(
      (item) => item.x === portal.arrival.x && item.y === portal.arrival.y,
    )
  )
    return null;
  return { map: target, position: { ...portal.arrival } };
}
