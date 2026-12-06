import worldTemplate from "./world-template.json" with { type: "json" };
import { serverMemberRoomOwnerKey, type ServerMemberRoomScope } from "./map-owner-key.js";

export const WORLD_SCHEMA_VERSION = 3 as const;
export const WORLD_TILE_SIZE = 24;
export const WORLD_MIN_MAP_SIZE = 4;
export const WORLD_MAX_MAP_SIZE = 64;
export const WORLD_MAX_MAPS = 32;
export const WORLD_MAX_FURNITURE = 256;
export const WORLD_MAX_DEFINITIONS = 256;
export const WORLD_MAX_ACTIONS = 8;
export const WORLD_MAX_ANIMATION_FRAMES = 10;
export const WORLD_MAX_CONTENT_ITEMS = 100;
export const WORLD_MAX_RETAINED_CONTENT_ITEMS = 4_096;
export const WORLD_MAX_CONTENT_CHARS = 4_096;

export type GridPoint = Readonly<{ column: number; row: number }>;
export type Anchor = Readonly<{ x: number; y: number }>;
export type Direction = "down" | "left" | "up" | "right";
export type Pose = "standing" | "walking" | "sitting" | "lying";
export const CHARACTER_ACTION_IDS = [
  "idle",
  "walk",
  "sit",
  "lie",
  "work",
  "work-seated",
  "exercise",
] as const;
export type CharacterActionId = (typeof CHARACTER_ACTION_IDS)[number];
export type DirectionPoints = Readonly<Partial<Record<Direction, Anchor>>>;
export type CharacterContactPoints = Readonly<
  Partial<Record<CharacterActionId, DirectionPoints>>
>;
export type LightingSettings = Readonly<{
  enabled: boolean;
  shadows: boolean;
  mode: "auto" | "manual";
  phase: "deep-night" | "dawn" | "morning" | "noon" | "afternoon" | "evening";
  weather:
    | "sunny"
    | "partly-cloudy"
    | "overcast"
    | "light-rain"
    | "heavy-rain"
    | "light-snow"
    | "heavy-snow";
  weatherEffects: boolean;
}>;
export type Animation = Readonly<{
  frames: ReadonlyArray<ImageRef>;
  directions?: Readonly<Partial<Record<Direction, ReadonlyArray<ImageRef>>>>;
  frameDurationMs: number;
  loop: boolean;
}>;
export type ImageRef =
  | Readonly<{ kind: "asset"; assetRef: string; width: number; height: number }>
  | Readonly<{
      kind: "atlas";
      url: string;
      columns: number;
      rows: number;
      column: number;
      row: number;
      width: number;
      height: number;
      preset?: string;
    }>
  | Readonly<{
      kind: "builtin";
      color: string;
      accentColor: string;
      edgeColor: string;
      pattern: "solid" | "boards" | "tiles" | "woven" | "tatami" | "panels";
      width: number;
      height: number;
    }>;
export type RoomEffect =
  | Readonly<{ kind: "state"; text: string; pose: Pose }>
  | Readonly<{ kind: "content_add"; contentKind: "text" | "image" | "web" }>
  | Readonly<{ kind: "content_view" }>
  | Readonly<{ kind: "shortcut"; bindingId: string }>
  | Readonly<{ kind: "animate"; animationId: string }>;
export type RoomAction = Readonly<{
  id: string;
  name: string;
  usePointId: string | null;
  duration: "state" | "temporary" | "using";
  effects: ReadonlyArray<RoomEffect>;
  characterAction?: CharacterActionId;
  characterDirection?: Direction | "auto";
  furnitureInFront?: boolean;
  usePointIds?: ReadonlyArray<string>;
  animationId?: string;
}>;
export type UsePoint = Readonly<{
  id: string;
  approach: GridPoint;
  position: GridPoint;
  direction: Direction;
  pose: Pose;
  capacity: number;
  label?: string;
  positions?: DirectionPoints;
}>;
export type FurnitureCellRule = Readonly<{
  x: number;
  y: number;
  blocked: boolean;
  interactive: boolean;
}>;
export type FurnitureShadow = Readonly<{
  enabled: boolean;
  width: number;
  depth: number;
  opacity: number;
}>;
export type FurnitureLight = Readonly<{
  enabled: boolean;
  kind: "lamp" | "window";
  cell?: Anchor;
  color: string;
  radius: number;
  intensity: number;
  activeActionIds?: ReadonlyArray<string>;
}>;
export type TileDefinition = Readonly<{
  id: string;
  version: number;
  name: string;
  walkable: boolean;
  image: ImageRef;
  animations: Readonly<Record<string, Animation>>;
  layer: "ground" | "wall" | "overlay";
}>;
export type FurnitureDefinition = Readonly<{
  id: string;
  version: number;
  name: string;
  category: string;
  footprint: Readonly<{ columns: number; rows: number }>;
  blocking: boolean;
  image: ImageRef;
  anchor: Anchor;
  animations: Readonly<Record<string, Animation>>;
  supportedOrientations: ReadonlyArray<Direction>;
  orientationImages: Readonly<Partial<Record<Direction, ImageRef>>>;
  usePoints: ReadonlyArray<UsePoint>;
  actions: ReadonlyArray<RoomAction>;
  renderHeight?: number;
  layer?: "floor" | "object" | "wall";
  cellRules?: ReadonlyArray<FurnitureCellRule>;
  capacity?: number;
  shadow?: FurnitureShadow;
  light?: FurnitureLight;
  defaultAnimationActionId?: string;
}>;
export type WorldContent =
  | Readonly<{ kind: "text"; text: string }>
  | Readonly<{ kind: "image" | "audio" | "video"; assetRef: string; mimeType: string; displayName: string }>
  | Readonly<{ kind: "web"; url: string; title: string }>;
export type ContentEntry = Readonly<{
  id: string;
  authorId: string;
  authorName: string;
  createdAt: string;
  content: WorldContent;
}>;
export type FurnitureInstance = Readonly<{
  id: string;
  definitionId: string;
  definitionVersion: number;
  position: GridPoint;
  orientation: Direction;
  blockingOverride: boolean | null;
  actions: ReadonlyArray<RoomAction> | null;
  content: ReadonlyArray<ContentEntry>;
  currentContentId: string | null;
  switchedBy: Readonly<{ memberId: string; displayName: string }> | null;
}>;
export type Portal = Readonly<{
  id: string;
  position: GridPoint;
  targetMapId: string;
  targetPosition: GridPoint;
  label: string;
  pairedPortalId?: string;
}>;
export type RoomMap = Readonly<{
  id: string;
  name: string;
  ownership:
    | Readonly<{ kind: "personal"; ownerId: string }>
    | Readonly<{ kind: "public" }>;
  columns: number;
  rows: number;
  tiles: ReadonlyArray<
    Readonly<{
      definitionId: string;
      walkableOverride: boolean | null;
    }>
  >;
  furniture: ReadonlyArray<FurnitureInstance>;
  portals: ReadonlyArray<Portal>;
  entry: GridPoint;
  outdoor?: boolean;
  wallHeight?: number;
  lighting?: LightingSettings;
}>;
export type CharacterDefinition = Readonly<{
  id: string;
  ownerId: string;
  name: string;
  image: ImageRef;
  directionImages?: Readonly<Partial<Record<Direction, ImageRef>>>;
  characterAnimations?: Readonly<Partial<Record<CharacterActionId, Animation>>>;
  contactPoints?: CharacterContactPoints;
}>;
export type Avatar = Readonly<{
  id: string;
  ownerId: string;
  name: string;
  image: ImageRef;
  anchor: Anchor;
  headAnchor: Anchor;
  poses: Readonly<
    Partial<
      Record<
        Pose,
        Readonly<{
          image: ImageRef | null;
          animation: Animation | null;
        }>
      >
    >
  >;
  directionImages?: Readonly<Partial<Record<Direction, ImageRef>>>;
  characterAnimations?: Readonly<Partial<Record<CharacterActionId, Animation>>>;
  contactPoints?: CharacterContactPoints;
  characterId?: string;
}>;
export type World = Readonly<{
  schemaVersion: typeof WORLD_SCHEMA_VERSION;
  id: string;
  revision: number;
  name: string;
  ownerId: string;
  stylePackId: string;
  maps: ReadonlyArray<RoomMap>;
  tileDefinitions: ReadonlyArray<TileDefinition>;
  furnitureDefinitions: ReadonlyArray<FurnitureDefinition>;
  avatars: ReadonlyArray<Avatar>;
  characterDefinitions?: ReadonlyArray<CharacterDefinition>;
}>;
export type MemberContext = Readonly<{
  memberId: string;
  role: "owner" | "admin" | "member";
  roomScope?: ServerMemberRoomScope;
  /** Presentation only; issued by the local native composition, never a server role. */
  nativeCore?: true;
}>;
export type WorldMember = MemberContext;
export type ValidationIssue = Readonly<{
  path: string;
  code: string;
  message: string;
}>;
export type ValidationResult = Readonly<{
  valid: boolean;
  issues: ReadonlyArray<ValidationIssue>;
}>;
export type UsePointOccupant = Readonly<{
  memberId: string;
  furnitureId: string;
  usePointId: string;
}>;

const ID_PATTERN = /^[A-Za-z0-9._:-]{1,128}$/;
// biome-ignore lint/suspicious/noControlCharactersInRegex: Content intentionally rejects controls while preserving tabs and newlines.
const UNSAFE_CONTENT_CONTROLS = /[\u0000-\u0008\u000b-\u001f\u007f]/;
// biome-ignore lint/suspicious/noControlCharactersInRegex: Visible labels intentionally reject control characters.
const UNSAFE_LABEL_CONTROLS = /[\u0000-\u001f\u007f]/;
const DIRECTIONS: ReadonlyArray<Direction> = ["down", "left", "up", "right"];
const POSES: ReadonlyArray<Pose> = ["standing", "walking", "sitting", "lying"];
const OFFICIAL_IMAGE_PRESET_PATTERN =
  /^(?:art:furniture:[a-z0-9_-]{1,40}:(?:down|left|up|right)|anim:furniture:(?:chair|tv|fireplace|cabinet|lamp):(?:down|left|up|right):[0-9])$/;

export function createDefaultWorld(ownerId: string): World {
  assertOwner(ownerId);
  const template = parseWorld(structuredClone(worldTemplate));
  return {
    ...template,
    ownerId,
    maps: template.maps.map((map) => ({
      ...map,
      ownership: { kind: "personal", ownerId },
    })),
    avatars: template.avatars.map((avatar) => ({ ...avatar, ownerId })),
    ...(template.characterDefinitions === undefined
      ? {}
      : {
          characterDefinitions: template.characterDefinitions.map(
            (character) => ({ ...character, ownerId }),
          ),
        }),
  };
}


export function createFurnitureInstance(
  id: string,
  definitionId: string,
  position: GridPoint,
  definitionVersion = 1,
): FurnitureInstance {
  return {
    id,
    definitionId,
    definitionVersion,
    position,
    orientation: "down",
    blockingOverride: null,
    actions: null,
    content: [],
    currentContentId: null,
    switchedBy: null,
  };
}

export function canEditMap(map: RoomMap, member: MemberContext): boolean {
  if (member.nativeCore === true || map.ownership.kind === "public") return true;
  const scope = member.roomScope;
  if (scope === undefined) return !map.ownership.ownerId.startsWith("member:")
    && map.ownership.ownerId === member.memberId;
  try {
    return scope.memberId === member.memberId && map.ownership.ownerId === serverMemberRoomOwnerKey(scope);
  } catch { return false; }
}

export function applyMapEdit(
  world: World,
  mapId: string,
  member: MemberContext,
  update: (map: RoomMap) => RoomMap,
): World {
  const current = mapById(world, mapId);
  if (current === null) throw new Error("pixel_room.map_not_found");
  if (!canEditMap(current, member))
    throw new Error("pixel_room.map_edit_denied");
  const next = update(current);
  if (next === current) return world;
  if (
    next.id !== current.id ||
    JSON.stringify(next.ownership) !== JSON.stringify(current.ownership)
  )
    throw new Error("pixel_room.map_identity_changed");
  const result = {
    ...world,
    maps: world.maps.map((map) => (map.id === mapId ? next : map)),
  };
  assertValidWorld(result);
  return result;
}

export function addContentEntry(
  world: World,
  mapId: string,
  furnitureId: string,
  entry: ContentEntry,
  member: MemberContext,
): World {
  if (entry.authorId !== member.memberId)
    throw new Error("pixel_room.content_author_mismatch");
  if (!validContent(entry.content))
    throw new Error("pixel_room.invalid_content");
  return updateContentFurniture(world, mapId, furnitureId, (instance) => {
    if (instance.content.length >= WORLD_MAX_CONTENT_ITEMS)
      throw new Error("pixel_room.content_capacity_reached");
    if (instance.content.some((current) => current.id === entry.id))
      throw new Error("pixel_room.content_id_conflict");
    return { ...instance, content: [...instance.content, entry] };
  });
}

export function switchCurrentContent(
  world: World,
  mapId: string,
  furnitureId: string,
  contentId: string | null,
  member: MemberContext & Readonly<{ displayName: string }>,
): World {
  return updateContentFurniture(world, mapId, furnitureId, (instance) => {
    if (
      contentId !== null &&
      !instance.content.some((entry) => entry.id === contentId)
    )
      throw new Error("pixel_room.content_not_found");
    if (instance.currentContentId === contentId) return instance;
    return {
      ...instance,
      currentContentId: contentId,
      switchedBy: {
        memberId: member.memberId,
        displayName: member.displayName,
      },
    };
  });
}

export function removeContentEntry(
  world: World,
  mapId: string,
  furnitureId: string,
  contentId: string,
  member: MemberContext,
): World {
  return updateContentFurniture(world, mapId, furnitureId, (instance) => {
    const entry = instance.content.find(
      (candidate) => candidate.id === contentId,
    );
    if (entry === undefined) return instance;
    if (
      entry.authorId !== member.memberId &&
      member.role !== "owner" &&
      member.role !== "admin"
    )
      throw new Error("pixel_room.content_edit_denied");
    return {
      ...instance,
      content: instance.content.filter(
        (candidate) => candidate.id !== contentId,
      ),
      currentContentId:
        instance.currentContentId === contentId
          ? null
          : instance.currentContentId,
      switchedBy:
        instance.currentContentId === contentId ? null : instance.switchedBy,
    };
  });
}

export function mapById(world: World, mapId: string): RoomMap | null {
  return world.maps.find((map) => map.id === mapId) ?? null;
}

export function furnitureDefinitionFor(
  world: World,
  instance: FurnitureInstance,
): FurnitureDefinition | null {
  return (
    world.furnitureDefinitions.find(
      (definition) =>
        definition.id === instance.definitionId &&
        definition.version === instance.definitionVersion,
    ) ?? null
  );
}

export function furnitureCells(
  world: World,
  instance: FurnitureInstance,
): ReadonlyArray<GridPoint> {
  const definition = furnitureDefinitionFor(world, instance);
  if (definition === null) return [];
  const footprint = furnitureFootprint(definition, instance.orientation);
  const cells: GridPoint[] = [];
  for (let row = 0; row < footprint.rows; row += 1) {
    for (let column = 0; column < footprint.columns; column += 1) {
      cells.push({
        column: instance.position.column + column,
        row: instance.position.row + row,
      });
    }
  }
  return cells;
}

export function furnitureFootprint(
  definition: FurnitureDefinition,
  orientation: Direction = "down",
): Readonly<{ columns: number; rows: number; renderHeight: number }> {
  const { columns, rows } = definition.footprint;
  const turned = orientation === "left" || orientation === "right";
  return {
    columns: turned ? rows : columns,
    rows: turned ? columns : rows,
    renderHeight:
      (turned ? columns : rows) + (definition.renderHeight ?? rows) - rows,
  };
}

export type FurnitureGroundCell = GridPoint &
  Readonly<{ blocked: boolean; interactive: boolean }>;

export function furnitureCellRules(
  world: World,
  instance: FurnitureInstance,
): ReadonlyArray<FurnitureGroundCell> {
  const definition = furnitureDefinitionFor(world, instance);
  if (definition === null) return [];
  const explicit =
    definition.cellRules === undefined
      ? null
      : new Map(
          definition.cellRules.map((cell) => [`${cell.x}:${cell.y}`, cell]),
        );
  const cells: FurnitureGroundCell[] = [];
  for (let row = 0; row < definition.footprint.rows; row += 1) {
    for (let column = 0; column < definition.footprint.columns; column += 1) {
      const rule = explicit?.get(`${column}:${row}`);
      const relative = orientFurniturePoint(
        definition,
        { column, row },
        instance.orientation,
      );
      cells.push({
        column: instance.position.column + relative.column,
        row: instance.position.row + relative.row,
        blocked:
          definition.layer !== "floor" &&
          definition.layer !== "wall" &&
          (instance.blockingOverride ??
            (explicit === null ? definition.blocking : rule?.blocked === true)),
        interactive:
          explicit === null
            ? (instance.actions ?? definition.actions).length > 0
            : rule?.interactive === true,
      });
    }
  }
  return cells;
}

export function furnitureUsePointPosition(
  world: World,
  instance: FurnitureInstance,
  pointId: string,
): GridPoint | null {
  const definition = furnitureDefinitionFor(world, instance);
  const point = definition?.usePoints.find((point) => point.id === pointId);
  if (definition === null || definition === undefined || point === undefined)
    return null;
  if (point.positions === undefined)
    return {
      column: instance.position.column + point.position.column,
      row: instance.position.row + point.position.row,
    };
  const normalized =
    point.positions[instance.orientation] ?? point.positions.down;
  if (normalized === undefined) return null;
  const layout = furnitureFootprint(definition, instance.orientation);
  const projected = {
    column:
      instance.position.column +
      Math.min(
        layout.columns - 1,
        Math.max(0, Math.floor(normalized.x * layout.columns)),
      ),
    row:
      instance.position.row +
      Math.min(
        layout.rows - 1,
        Math.max(
          0,
          Math.floor(
            normalized.y * layout.renderHeight -
              (layout.renderHeight - layout.rows),
          ),
        ),
      ),
  };
  const selected = furnitureCellRules(world, instance)
    .filter((cell) => cell.blocked || cell.interactive)
    .sort(
      (left, right) =>
        distance(left, projected) - distance(right, projected) ||
        left.row - right.row ||
        left.column - right.column,
    )[0];
  return selected === undefined
    ? null
    : { column: selected.column, row: selected.row };
}

export function connectedFurnitureUseCells(
  world: World,
  mapId: string,
  instance: FurnitureInstance,
  from: GridPoint,
): ReadonlyArray<GridPoint> {
  const map = mapById(world, mapId);
  const definition = furnitureDefinitionFor(world, instance);
  if (map === null || definition === null) return [];
  const definitions = new Map(
    world.tileDefinitions.map((definition) => [definition.id, definition]),
  );
  const otherBlocked = new Set(
    map.furniture
      .filter((other) => other.id !== instance.id)
      .flatMap((other) =>
        furnitureCellRules(world, other)
          .filter((cell) => cell.blocked)
          .map((cell) => `${cell.column}:${cell.row}`),
      ),
  );
  const cells = new Map(
    furnitureCellRules(world, instance)
      .filter((cell) => {
        if (
          !insideMap(map, cell) ||
          (!cell.blocked && !cell.interactive) ||
          otherBlocked.has(`${cell.column}:${cell.row}`)
        )
          return false;
        const tile = map.tiles[pointIndex(map, cell)]!;
        return (
          definition.layer === "wall" ||
          (tile.walkableOverride ??
            definitions.get(tile.definitionId)?.walkable ??
            false)
        );
      })
      .map((cell) => [`${cell.column}:${cell.row}`, cell]),
  );
  const start = cells.get(`${from.column}:${from.row}`);
  if (start === undefined) return [];
  const result: GridPoint[] = [{ column: start.column, row: start.row }];
  const seen = new Set([`${start.column}:${start.row}`]);
  for (let index = 0; index < result.length; index += 1) {
    for (const neighbor of neighboringPoints(result[index]!)) {
      const key = `${neighbor.column}:${neighbor.row}`;
      const next = cells.get(key);
      if (next !== undefined && !seen.has(key)) {
        seen.add(key);
        result.push({ column: next.column, row: next.row });
      }
    }
  }
  return result;
}

export function furnitureUsePointApproach(
  world: World,
  mapId: string,
  instance: FurnitureInstance,
  pointId: string,
  from?: GridPoint,
): GridPoint | null {
  const map = mapById(world, mapId);
  const definition = furnitureDefinitionFor(world, instance);
  const point = definition?.usePoints.find((point) => point.id === pointId);
  if (map === null || point === undefined) return null;
  if (point.positions === undefined)
    return {
      column: instance.position.column + point.approach.column,
      row: instance.position.row + point.approach.row,
    };
  const position = furnitureUsePointPosition(world, instance, pointId);
  if (position === null) return null;
  const mask = walkabilityMask(world, map);
  const reachable = reachableCells(map, mask, from ?? map.entry);
  const candidates = connectedFurnitureUseCells(
    world,
    mapId,
    instance,
    position,
  )
    .flatMap((cell) => [cell, ...neighboringPoints(cell)])
    .filter(
      (cell) => insideMap(map, cell) && reachable[pointIndex(map, cell)] === 1,
    );
  return (
    candidates.sort(
      (left, right) =>
        distance(left, position) - distance(right, position) ||
        left.row - right.row ||
        left.column - right.column,
    )[0] ?? null
  );
}

function orientFurniturePoint(
  definition: FurnitureDefinition,
  point: GridPoint,
  direction: Direction,
): GridPoint {
  const { columns, rows } = definition.footprint;
  if (direction === "up")
    return { column: columns - 1 - point.column, row: rows - 1 - point.row };
  if (direction === "left")
    return { column: rows - 1 - point.row, row: point.column };
  if (direction === "right")
    return { column: point.row, row: columns - 1 - point.column };
  return point;
}
function distance(left: GridPoint, right: GridPoint): number {
  return Math.abs(left.column - right.column) + Math.abs(left.row - right.row);
}
function neighboringPoints(point: GridPoint): GridPoint[] {
  return [
    { column: point.column - 1, row: point.row },
    { column: point.column + 1, row: point.row },
    { column: point.column, row: point.row - 1 },
    { column: point.column, row: point.row + 1 },
  ];
}

export function isWalkable(
  world: World,
  mapId: string,
  point: GridPoint,
): boolean {
  const map = mapById(world, mapId);
  if (map === null || !insideMap(map, point)) return false;
  const tile = map.tiles[point.row * map.columns + point.column];
  const definition = world.tileDefinitions.find(
    (entry) => entry.id === tile?.definitionId,
  );
  if (
    tile === undefined ||
    definition === undefined ||
    !(tile.walkableOverride ?? definition.walkable)
  )
    return false;
  return !map.furniture.some((instance) =>
    furnitureCellRules(world, instance).some(
      (cell) => cell.blocked && samePoint(cell, point),
    ),
  );
}

export function findPath(
  world: World,
  mapId: string,
  start: GridPoint,
  end: GridPoint,
): ReadonlyArray<GridPoint> | null {
  const map = mapById(world, mapId);
  if (
    map === null ||
    !isWalkable(world, mapId, start) ||
    !isWalkable(world, mapId, end)
  )
    return null;
  const mask = walkabilityMask(world, map);
  const startIndex = pointIndex(map, start);
  const endIndex = pointIndex(map, end);
  const parents = new Int32Array(mask.length).fill(-1);
  const queue = new Int32Array(mask.length);
  let read = 0;
  let write = 1;
  queue[0] = startIndex;
  parents[startIndex] = startIndex;
  while (read < write) {
    const index = queue[read++]!;
    if (index === endIndex) {
      const path: GridPoint[] = [];
      let cursor = endIndex;
      while (cursor !== startIndex) {
        path.push(indexPoint(map, cursor));
        cursor = parents[cursor]!;
      }
      path.push(start);
      return path.reverse();
    }
    for (const neighbor of neighborIndices(map, index)) {
      if (mask[neighbor] === 1 && parents[neighbor] === -1) {
        parents[neighbor] = index;
        queue[write++] = neighbor;
      }
    }
  }
  return null;
}

export function portalAt(map: RoomMap, point: GridPoint): Portal | null {
  return (
    map.portals.find((portal) => samePoint(portal.position, point)) ?? null
  );
}

export function safePortalDestination(
  world: World,
  portal: Portal,
): Readonly<{ mapId: string; position: GridPoint }> | null {
  const map = mapById(world, portal.targetMapId);
  if (map === null || !isWalkable(world, map.id, portal.targetPosition))
    return null;
  if (portalAt(map, portal.targetPosition) === null)
    return { mapId: map.id, position: portal.targetPosition };
  const safe = nearestSafePoint(
    world,
    map.id,
    portal.targetPosition,
    true,
    true,
  );
  return safe === null ? null : { mapId: map.id, position: safe };
}

export function nearestSafePoint(
  world: World,
  mapId: string,
  point: GridPoint,
  excludePortals = false,
  stayOnWalkable = false,
): GridPoint | null {
  const map = mapById(world, mapId);
  if (map === null) return null;
  const start = {
    column: Math.max(0, Math.min(map.columns - 1, Math.round(point.column))),
    row: Math.max(0, Math.min(map.rows - 1, Math.round(point.row))),
  };
  const mask = walkabilityMask(world, map);
  const queue = new Int32Array(mask.length);
  const seen = new Uint8Array(mask.length);
  queue[0] = pointIndex(map, start);
  seen[queue[0]] = 1;
  let read = 0;
  let write = 1;
  while (read < write) {
    const index = queue[read++]!;
    const candidate = indexPoint(map, index);
    if (
      mask[index] === 1 &&
      (!excludePortals || portalAt(map, candidate) === null)
    )
      return candidate;
    for (const neighbor of neighborIndices(map, index)) {
      if (seen[neighbor] === 0 && (!stayOnWalkable || mask[neighbor] === 1)) {
        seen[neighbor] = 1;
        queue[write++] = neighbor;
      }
    }
  }
  return null;
}

export function canUsePoint(
  definition: FurnitureDefinition,
  furnitureId: string,
  usePointId: string,
  memberId: string,
  occupants: ReadonlyArray<UsePointOccupant>,
): boolean {
  const point = definition.usePoints.find(
    (candidate) => candidate.id === usePointId,
  );
  if (point === undefined) return false;
  const others = occupants.filter(
    (entry) => entry.furnitureId === furnitureId && entry.memberId !== memberId,
  );
  return (
    others.filter((entry) => entry.usePointId === usePointId).length <
      point.capacity &&
    (definition.capacity === undefined || others.length < definition.capacity)
  );
}

export function avatarImageForPose(
  avatar: Avatar,
  pose: Pose,
  frame = 0,
  reducedMotion = false,
): ImageRef {
  const entry = avatar.poses[pose];
  const frames = entry?.animation?.frames;
  return !reducedMotion && frames !== undefined && frames.length > 0
    ? (frames[Math.max(0, Math.trunc(frame)) % frames.length] ?? avatar.image)
    : (entry?.image ?? avatar.image);
}

export function collectAssetRefs(world: World): ReadonlySet<string> {
  const refs = new Set<string>();
  const visit = (value: unknown): void => {
    if (Array.isArray(value)) {
      for (const entry of value) visit(entry);
      return;
    }
    if (!isRecord(value)) return;
    if (typeof value.assetRef === "string") refs.add(value.assetRef);
    for (const entry of Object.values(value)) visit(entry);
  };
  visit(world);
  return refs;
}


export function validateWorld(
  world: World,
  options: Readonly<{ forPublish?: boolean }> = {},
): ValidationResult {
  const issues: ValidationIssue[] = [];
  validateStructure(world, issues);
  if (issues.length > 0) return { valid: false, issues };
  validateReferences(world, issues, options.forPublish ?? false);
  return { valid: issues.length === 0, issues };
}

export function parseWorld(value: unknown): World {
  const issues: ValidationIssue[] = [];
  validateStructure(value, issues);
  if (issues.length > 0) throw new WorldValidationError(issues);
  const world = value as World;
  validateReferences(world, issues, false);
  if (issues.length > 0) throw new WorldValidationError(issues);
  return world;
}

export function assertValidWorld(world: World, forPublish = false): void {
  const validation = validateWorld(world, { forPublish });
  if (!validation.valid) throw new WorldValidationError(validation.issues);
}

export class WorldValidationError extends Error {
  readonly issues: ReadonlyArray<ValidationIssue>;
  constructor(issues: ReadonlyArray<ValidationIssue>) {
    super(
      `pixel_room.invalid_world: ${issues[0]?.path ?? "world"} ${issues[0]?.code ?? "unknown"}`,
    );
    this.name = "WorldValidationError";
    this.issues = issues;
  }
}

export function normalizeContentUrl(value: string): string | null {
  if (value.length > 2_048) return null;
  try {
    const parsed = new URL(value.trim());
    return (parsed.protocol === "http:" || parsed.protocol === "https:") &&
      parsed.username === "" &&
      parsed.password === "" &&
      parsed.href.length <= 2_048
      ? parsed.href
      : null;
  } catch {
    return null;
  }
}


function walkabilityMask(world: World, map: RoomMap): Uint8Array {
  const definitions = new Map(
    world.tileDefinitions.map((definition) => [definition.id, definition]),
  );
  const mask = Uint8Array.from(map.tiles, (tile) =>
    (tile.walkableOverride ??
    definitions.get(tile.definitionId)?.walkable ??
    false)
      ? 1
      : 0,
  );
  for (const instance of map.furniture) {
    for (const point of furnitureCellRules(world, instance))
      if (point.blocked && insideMap(map, point))
        mask[pointIndex(map, point)] = 0;
  }
  return mask;
}

function updateContentFurniture(
  world: World,
  mapId: string,
  furnitureId: string,
  update: (instance: FurnitureInstance) => FurnitureInstance,
): World {
  const map = mapById(world, mapId);
  if (map === null) throw new Error("pixel_room.map_not_found");
  const instance = map.furniture.find(
    (candidate) => candidate.id === furnitureId,
  );
  if (instance === undefined) throw new Error("pixel_room.furniture_not_found");
  const next = update(instance);
  if (next === instance) return world;
  const result = {
    ...world,
    maps: world.maps.map((candidate) =>
      candidate.id === mapId
        ? {
            ...candidate,
            furniture: candidate.furniture.map((entry) =>
              entry.id === furnitureId ? next : entry,
            ),
          }
        : candidate,
    ),
  };
  assertValidWorld(result);
  return result;
}

function neighborIndices(map: RoomMap, index: number): number[] {
  const column = index % map.columns;
  const row = Math.floor(index / map.columns);
  const neighbors: number[] = [];
  if (row > 0) neighbors.push(index - map.columns);
  if (column > 0) neighbors.push(index - 1);
  if (column + 1 < map.columns) neighbors.push(index + 1);
  if (row + 1 < map.rows) neighbors.push(index + map.columns);
  return neighbors;
}

function pointIndex(map: RoomMap, point: GridPoint): number {
  return point.row * map.columns + point.column;
}
function indexPoint(map: RoomMap, index: number): GridPoint {
  return { column: index % map.columns, row: Math.floor(index / map.columns) };
}
function samePoint(left: GridPoint, right: GridPoint): boolean {
  return left.column === right.column && left.row === right.row;
}
function insideMap(map: RoomMap, point: GridPoint): boolean {
  return (
    Number.isSafeInteger(point.column) &&
    Number.isSafeInteger(point.row) &&
    point.column >= 0 &&
    point.row >= 0 &&
    point.column < map.columns &&
    point.row < map.rows
  );
}
function assertOwner(ownerId: string): void {
  if (!visibleText(ownerId, 256)) throw new Error("pixel_room.invalid_owner");
}

function validateStructure(value: unknown, issues: ValidationIssue[]): void {
  const fail = (path: string, code: string, message = code): void => {
    issues.push({ path, code, message });
  };
  if (!isRecord(value)) {
    fail("world", "object_required");
    return;
  }
  if (value.schemaVersion !== WORLD_SCHEMA_VERSION)
    fail("schemaVersion", "unsupported_version");
  if (!validId(value.id)) fail("id", "invalid_id");
  if (!nonNegativeInteger(value.revision)) fail("revision", "invalid_revision");
  if (!visibleText(value.name, 64)) fail("name", "invalid_name");
  if (!visibleText(value.ownerId, 256)) fail("ownerId", "invalid_owner");
  if (!validId(value.stylePackId)) fail("stylePackId", "invalid_style");
  if (!boundedArray(value.maps, 1, WORLD_MAX_MAPS))
    fail("maps", "invalid_map_count");
  if (!boundedArray(value.tileDefinitions, 1, WORLD_MAX_DEFINITIONS))
    fail("tileDefinitions", "invalid_definition_count");
  if (!boundedArray(value.furnitureDefinitions, 0, WORLD_MAX_DEFINITIONS))
    fail("furnitureDefinitions", "invalid_definition_count");
  if (!boundedArray(value.avatars, 1, 64))
    fail("avatars", "invalid_avatar_count");
  if (
    value.characterDefinitions !== undefined &&
    !boundedArray(value.characterDefinitions, 0, WORLD_MAX_DEFINITIONS)
  )
    fail("characterDefinitions", "invalid_character_count");
  if (issues.length > 0) return;
  const tiles = value.tileDefinitions as unknown[];
  for (const [index, candidate] of tiles.entries()) {
    const path = `tileDefinitions.${index}`;
    if (
      !isRecord(candidate) ||
      !validId(candidate.id) ||
      !positiveInteger(candidate.version) ||
      !visibleText(candidate.name, 64) ||
      typeof candidate.walkable !== "boolean" ||
      !["ground", "wall", "overlay"].includes(candidate.layer as string)
    ) {
      fail(path, "invalid_tile_definition");
      continue;
    }
    validateImage(candidate.image, `${path}.image`, fail);
    validateAnimations(candidate.animations, `${path}.animations`, fail);
  }
  for (const [index, candidate] of (
    value.furnitureDefinitions as unknown[]
  ).entries()) {
    const path = `furnitureDefinitions.${index}`;
    if (
      !isRecord(candidate) ||
      !validId(candidate.id) ||
      !positiveInteger(candidate.version) ||
      !visibleText(candidate.name, 64) ||
      !visibleText(candidate.category, 64) ||
      typeof candidate.blocking !== "boolean" ||
      !validFootprint(candidate.footprint) ||
      !validAnchor(candidate.anchor) ||
      !boundedArray(candidate.supportedOrientations, 1, 4) ||
      !candidate.supportedOrientations.every((direction) =>
        DIRECTIONS.includes(direction as Direction),
      ) ||
      !isRecord(candidate.orientationImages) ||
      !boundedArray(candidate.usePoints, 0, 16)
    ) {
      fail(path, "invalid_furniture_definition");
      continue;
    }
    validateImage(candidate.image, `${path}.image`, fail);
    validateAnimations(candidate.animations, `${path}.animations`, fail);
    validateFurniturePresentation(candidate, path, fail);
    for (const [direction, image] of Object.entries(
      candidate.orientationImages,
    )) {
      if (!DIRECTIONS.includes(direction as Direction))
        fail(`${path}.orientationImages.${direction}`, "invalid_direction");
      validateImage(image, `${path}.orientationImages.${direction}`, fail);
    }
    for (const [pointIndex, point] of candidate.usePoints.entries()) {
      if (
        !isRecord(point) ||
        !validId(point.id) ||
        !validGridPoint(point.approach, true) ||
        !validGridPoint(point.position, true) ||
        !DIRECTIONS.includes(point.direction as Direction) ||
        !POSES.includes(point.pose as Pose) ||
        !integerBetween(point.capacity, 1, 16)
      )
        fail(`${path}.usePoints.${pointIndex}`, "invalid_use_point");
      else {
        if (point.label !== undefined && !visibleText(point.label, 64))
          fail(`${path}.usePoints.${pointIndex}.label`, "invalid_label");
        if (point.positions !== undefined)
          validateDirectionPoints(
            point.positions,
            `${path}.usePoints.${pointIndex}.positions`,
            fail,
            true,
          );
      }
    }
    validateActions(candidate.actions, `${path}.actions`, fail);
  }
  for (const [index, candidate] of (value.avatars as unknown[]).entries()) {
    const path = `avatars.${index}`;
    if (
      !isRecord(candidate) ||
      !validId(candidate.id) ||
      !visibleText(candidate.ownerId, 256) ||
      !visibleText(candidate.name, 128) ||
      !validAnchor(candidate.anchor) ||
      !validAnchor(candidate.headAnchor) ||
      !isRecord(candidate.poses)
    ) {
      fail(path, "invalid_avatar");
      continue;
    }
    validateImage(candidate.image, `${path}.image`, fail);
    validateCharacterPresentation(candidate, path, fail);
    if (candidate.characterId !== undefined && !validId(candidate.characterId))
      fail(`${path}.characterId`, "invalid_character_id");
    for (const [pose, entry] of Object.entries(candidate.poses)) {
      if (!POSES.includes(pose as Pose) || !isRecord(entry)) {
        fail(`${path}.poses.${pose}`, "invalid_pose");
        continue;
      }
      if (entry.image !== null)
        validateImage(entry.image, `${path}.poses.${pose}.image`, fail);
      if (entry.animation !== null)
        validateAnimation(
          entry.animation,
          `${path}.poses.${pose}.animation`,
          fail,
        );
    }
  }
  for (const [index, candidate] of (
    (value.characterDefinitions ?? []) as unknown[]
  ).entries()) {
    const path = `characterDefinitions.${index}`;
    if (
      !isRecord(candidate) ||
      !validId(candidate.id) ||
      !visibleText(candidate.ownerId, 256) ||
      !visibleText(candidate.name, 128)
    ) {
      fail(path, "invalid_character_definition");
      continue;
    }
    validateImage(candidate.image, `${path}.image`, fail);
    validateCharacterPresentation(candidate, path, fail);
  }
  for (const [index, candidate] of (value.maps as unknown[]).entries()) {
    const path = `maps.${index}`;
    if (
      !isRecord(candidate) ||
      !validId(candidate.id) ||
      !visibleText(candidate.name, 64) ||
      !integerBetween(
        candidate.columns,
        WORLD_MIN_MAP_SIZE,
        WORLD_MAX_MAP_SIZE,
      ) ||
      !integerBetween(candidate.rows, WORLD_MIN_MAP_SIZE, WORLD_MAX_MAP_SIZE) ||
      !isRecord(candidate.ownership) ||
      !(
        candidate.ownership.kind === "public" ||
        (candidate.ownership.kind === "personal" &&
          visibleText(candidate.ownership.ownerId, 256))
      ) ||
      !Array.isArray(candidate.tiles) ||
      candidate.tiles.length !==
        Number(candidate.columns) * Number(candidate.rows) ||
      !boundedArray(candidate.furniture, 0, WORLD_MAX_FURNITURE) ||
      !boundedArray(candidate.portals, 0, 64) ||
      !validGridPoint(candidate.entry)
    ) {
      fail(path, "invalid_map");
      continue;
    }
    if (
      candidate.outdoor !== undefined &&
      typeof candidate.outdoor !== "boolean"
    )
      fail(`${path}.outdoor`, "invalid_outdoor");
    if (
      candidate.wallHeight !== undefined &&
      !integerBetween(candidate.wallHeight, 2, 8)
    )
      fail(`${path}.wallHeight`, "invalid_wall_height");
    if (candidate.lighting !== undefined)
      validateLighting(candidate.lighting, `${path}.lighting`, fail);
    for (const [tileIndex, tile] of candidate.tiles.entries()) {
      if (
        !isRecord(tile) ||
        !validId(tile.definitionId) ||
        !(
          tile.walkableOverride === null ||
          typeof tile.walkableOverride === "boolean"
        )
      )
        fail(`${path}.tiles.${tileIndex}`, "invalid_tile");
    }
    for (const [furnitureIndex, instance] of candidate.furniture.entries()) {
      const instancePath = `${path}.furniture.${furnitureIndex}`;
      if (
        !isRecord(instance) ||
        !validId(instance.id) ||
        !validId(instance.definitionId) ||
        !positiveInteger(instance.definitionVersion) ||
        !validGridPoint(instance.position) ||
        !DIRECTIONS.includes(instance.orientation as Direction) ||
        !(
          instance.blockingOverride === null ||
          typeof instance.blockingOverride === "boolean"
        ) ||
        !boundedArray(instance.content, 0, WORLD_MAX_RETAINED_CONTENT_ITEMS) ||
        !(
          instance.currentContentId === null ||
          validId(instance.currentContentId)
        ) ||
        !(
          instance.switchedBy === null ||
          (isRecord(instance.switchedBy) &&
            visibleText(instance.switchedBy.memberId, 256) &&
            visibleText(instance.switchedBy.displayName, 128))
        )
      ) {
        fail(instancePath, "invalid_furniture_instance");
        continue;
      }
      if (instance.actions !== null)
        validateActions(instance.actions, `${instancePath}.actions`, fail);
      for (const [contentIndex, entry] of instance.content.entries()) {
        if (
          !isRecord(entry) ||
          !validId(entry.id) ||
          !visibleText(entry.authorId, 256) ||
          !visibleText(entry.authorName, 128) ||
          !validContentTimestamp(entry.createdAt) ||
          !validContent(entry.content, true)
        )
          fail(`${instancePath}.content.${contentIndex}`, "invalid_content");
      }
    }
    for (const [portalIndex, portal] of candidate.portals.entries()) {
      if (
        !isRecord(portal) ||
        !validId(portal.id) ||
        !validGridPoint(portal.position) ||
        !validId(portal.targetMapId) ||
        !validGridPoint(portal.targetPosition) ||
        !visibleText(portal.label, 64) ||
        (portal.pairedPortalId !== undefined && !validId(portal.pairedPortalId))
      )
        fail(`${path}.portals.${portalIndex}`, "invalid_portal");
    }
  }
}

function validateReferences(
  world: World,
  issues: ValidationIssue[],
  forPublish: boolean,
): void {
  const fail = (path: string, code: string): void => {
    issues.push({ path, code, message: code });
  };
  checkUnique(
    world.maps.map((map) => map.id),
    "maps",
    fail,
  );
  checkUnique(
    world.tileDefinitions.map((definition) => definition.id),
    "tileDefinitions",
    fail,
  );
  checkUnique(
    world.furnitureDefinitions.map(
      (definition) => `${definition.id}:${definition.version}`,
    ),
    "furnitureDefinitions",
    fail,
  );
  checkUnique(
    world.avatars.map((avatar) => avatar.id),
    "avatars",
    fail,
  );
  checkUnique(
    (world.characterDefinitions ?? []).map((character) => character.id),
    "characterDefinitions",
    fail,
  );
  for (const definition of world.furnitureDefinitions) {
    checkUnique(
      definition.actions.map((action) => action.id),
      `furnitureDefinitions.${definition.id}.actions`,
      fail,
    );
    checkUnique(
      definition.usePoints.map((point) => point.id),
      `furnitureDefinitions.${definition.id}.usePoints`,
      fail,
    );
    const points = new Set(definition.usePoints.map((point) => point.id));
    for (const action of definition.actions) {
      validateActionReferences(
        action,
        definition,
        points,
        `furnitureDefinitions.${definition.id}.actions.${action.id}`,
        fail,
      );
    }
    if (
      definition.defaultAnimationActionId !== undefined &&
      !definition.actions.some(
        (action) =>
          action.id === definition.defaultAnimationActionId &&
          actionHasAnimation(action, definition),
      )
    )
      fail(
        `furnitureDefinitions.${definition.id}.defaultAnimationActionId`,
        "missing_animation_action",
      );
    for (const actionId of definition.light?.activeActionIds ?? [])
      if (
        !definition.actions.some(
          (action) =>
            action.id === actionId && actionHasAnimation(action, definition),
        )
      )
        fail(
          `furnitureDefinitions.${definition.id}.light.activeActionIds`,
          "missing_animation_action",
        );
    for (const direction of definition.supportedOrientations)
      if (
        direction !== "down" &&
        definition.orientationImages[direction] === undefined
      )
        fail(
          `furnitureDefinitions.${definition.id}.supportedOrientations`,
          "missing_orientation_image",
        );
  }
  for (const map of world.maps) {
    const path = `maps.${map.id}`;
    const mask = walkabilityMask(world, map);
    const reachable = forPublish ? reachableCells(map, mask, map.entry) : null;
    checkUnique(
      map.furniture.map((instance) => instance.id),
      `${path}.furniture`,
      fail,
    );
    checkUnique(
      map.portals.map((portal) => portal.id),
      `${path}.portals`,
      fail,
    );
    checkUnique(
      map.portals.map(
        (portal) => `${portal.position.column}:${portal.position.row}`,
      ),
      `${path}.portals`,
      fail,
    );
    const tileIds = new Set(
      world.tileDefinitions.map((definition) => definition.id),
    );
    if (map.tiles.some((tile) => !tileIds.has(tile.definitionId)))
      fail(`${path}.tiles`, "missing_tile_definition");
    if (!insideMap(map, map.entry)) fail(`${path}.entry`, "outside_map");
    const occupied = new Set<number>();
    for (const instance of map.furniture) {
      const instancePath = `${path}.furniture.${instance.id}`;
      const definition = furnitureDefinitionFor(world, instance);
      if (definition === null) {
        fail(instancePath, "missing_furniture_definition");
        continue;
      }
      if (!definition.supportedOrientations.includes(instance.orientation))
        fail(instancePath, "unsupported_orientation");
      for (const cell of furnitureCellRules(world, instance)) {
        if (!insideMap(map, cell)) {
          fail(instancePath, "outside_map");
          break;
        }
        if (cell.blocked) {
          const index = pointIndex(map, cell);
          if (occupied.has(index)) fail(instancePath, "blocking_overlap");
          occupied.add(index);
        }
      }
      checkUnique(
        instance.content.map((entry) => entry.id),
        `${instancePath}.content`,
        fail,
      );
      if (
        instance.currentContentId !== null &&
        !instance.content.some(
          (entry) => entry.id === instance.currentContentId,
        )
      )
        fail(instancePath, "missing_current_content");
      if (instance.actions !== null) {
        const points = new Set(definition.usePoints.map((point) => point.id));
        checkUnique(
          instance.actions.map((action) => action.id),
          `${instancePath}.actions`,
          fail,
        );
        for (const action of instance.actions) {
          validateActionReferences(
            action,
            definition,
            points,
            `${instancePath}.actions.${action.id}`,
            fail,
          );
        }
      }
      if (forPublish) {
        for (const point of definition.usePoints) {
          const approach = furnitureUsePointApproach(
            world,
            map.id,
            instance,
            point.id,
          );
          if (approach === null) {
            fail(
              `${instancePath}.usePoints.${point.id}`,
              "unreachable_use_point",
            );
            continue;
          }
          if (
            !insideMap(map, approach) ||
            reachable?.[pointIndex(map, approach)] !== 1
          )
            fail(
              `${instancePath}.usePoints.${point.id}`,
              "unreachable_use_point",
            );
        }
      }
    }
    if (!forPublish) continue;
    if (!isWalkable(world, map.id, map.entry))
      fail(`${path}.entry`, "blocked_entry");
    for (const portal of map.portals) {
      const portalPath = `${path}.portals.${portal.id}`;
      if (!isWalkable(world, map.id, portal.position))
        fail(portalPath, "blocked_portal");
      const target = safePortalDestination(world, portal);
      if (target === null) fail(portalPath, "invalid_portal_target");
      if (
        !insideMap(map, portal.position) ||
        reachable?.[pointIndex(map, portal.position)] !== 1
      )
        fail(portalPath, "unreachable_portal");
    }
  }
}

function reachableCells(
  map: RoomMap,
  mask: Uint8Array,
  start: GridPoint,
): Uint8Array {
  const seen = new Uint8Array(mask.length);
  if (!insideMap(map, start) || mask[pointIndex(map, start)] !== 1) return seen;
  const queue = new Int32Array(mask.length);
  queue[0] = pointIndex(map, start);
  seen[queue[0]] = 1;
  let read = 0;
  let write = 1;
  while (read < write) {
    const index = queue[read++]!;
    for (const neighbor of neighborIndices(map, index)) {
      if (mask[neighbor] === 1 && seen[neighbor] === 0) {
        seen[neighbor] = 1;
        queue[write++] = neighbor;
      }
    }
  }
  return seen;
}

type ValidationFailure = (path: string, code: string, message?: string) => void;
function validateFurniturePresentation(
  value: Record<string, unknown>,
  path: string,
  fail: ValidationFailure,
): void {
  const footprint = value.footprint as { columns: number; rows: number };
  if (
    value.renderHeight !== undefined &&
    !integerBetween(value.renderHeight, footprint.rows, 32)
  )
    fail(`${path}.renderHeight`, "invalid_render_height");
  if (
    value.layer !== undefined &&
    !["floor", "object", "wall"].includes(value.layer as string)
  )
    fail(`${path}.layer`, "invalid_layer");
  if (value.layer === "wall" && footprint.rows !== 1)
    fail(`${path}.layer`, "invalid_wall_footprint");
  if (value.capacity !== undefined && !integerBetween(value.capacity, 1, 4))
    fail(`${path}.capacity`, "invalid_capacity");
  if (
    value.defaultAnimationActionId !== undefined &&
    !validId(value.defaultAnimationActionId)
  )
    fail(`${path}.defaultAnimationActionId`, "invalid_action_id");
  if (value.cellRules !== undefined) {
    if (!boundedArray(value.cellRules, 0, footprint.columns * footprint.rows))
      fail(`${path}.cellRules`, "invalid_cells");
    else {
      const cells: string[] = [];
      for (const [index, cell] of value.cellRules.entries()) {
        if (
          !isRecord(cell) ||
          !integerBetween(cell.x, 0, footprint.columns - 1) ||
          !integerBetween(cell.y, 0, footprint.rows - 1) ||
          typeof cell.blocked !== "boolean" ||
          typeof cell.interactive !== "boolean"
        ) {
          fail(`${path}.cellRules.${index}`, "invalid_cell");
          continue;
        }
        cells.push(`${cell.x}:${cell.y}`);
        if (cell.blocked && (value.layer === "floor" || value.layer === "wall"))
          fail(`${path}.cellRules.${index}`, "nonobject_blocking");
      }
      checkUnique(cells, `${path}.cellRules`, fail);
    }
  }
  if (value.shadow !== undefined) {
    const shadow = value.shadow;
    if (
      !isRecord(shadow) ||
      typeof shadow.enabled !== "boolean" ||
      !numberBetween(shadow.width, 0.25, 12) ||
      !numberBetween(shadow.depth, 0.25, 12) ||
      !numberBetween(shadow.opacity, 0, 0.6)
    )
      fail(`${path}.shadow`, "invalid_shadow");
  }
  if (value.light !== undefined) {
    const light = value.light;
    if (
      !isRecord(light) ||
      typeof light.enabled !== "boolean" ||
      !["lamp", "window"].includes(light.kind as string) ||
      !validColor(light.color) ||
      !numberBetween(light.radius, 0.5, 12) ||
      !numberBetween(light.intensity, 0, 1)
    ) {
      fail(`${path}.light`, "invalid_light");
      return;
    }
    if (
      light.cell !== undefined &&
      (!isRecord(light.cell) ||
        !integerBetween(light.cell.x, 0, footprint.columns - 1) ||
        !integerBetween(light.cell.y, 0, footprint.rows - 1))
    )
      fail(`${path}.light.cell`, "invalid_light_cell");
    if (light.activeActionIds !== undefined) {
      if (
        !boundedArray(light.activeActionIds, 0, WORLD_MAX_ACTIONS) ||
        !light.activeActionIds.every(validId)
      )
        fail(`${path}.light.activeActionIds`, "invalid_action_ids");
      else
        checkUnique(
          light.activeActionIds,
          `${path}.light.activeActionIds`,
          fail,
        );
    }
  }
}
function validateCharacterPresentation(
  value: Record<string, unknown>,
  path: string,
  fail: ValidationFailure,
): void {
  if (value.directionImages !== undefined) {
    if (
      !isRecord(value.directionImages) ||
      Object.keys(value.directionImages).length > 4
    )
      fail(`${path}.directionImages`, "invalid_directions");
    else
      for (const [direction, image] of Object.entries(value.directionImages)) {
        if (!DIRECTIONS.includes(direction as Direction))
          fail(`${path}.directionImages.${direction}`, "invalid_direction");
        validateImage(image, `${path}.directionImages.${direction}`, fail);
      }
  }
  if (value.characterAnimations !== undefined) {
    if (
      !isRecord(value.characterAnimations) ||
      Object.keys(value.characterAnimations).length >
        CHARACTER_ACTION_IDS.length
    )
      fail(`${path}.characterAnimations`, "invalid_character_animations");
    else
      for (const [action, animation] of Object.entries(
        value.characterAnimations,
      )) {
        if (!CHARACTER_ACTION_IDS.includes(action as CharacterActionId))
          fail(
            `${path}.characterAnimations.${action}`,
            "invalid_character_action",
          );
        validateAnimation(
          animation,
          `${path}.characterAnimations.${action}`,
          fail,
        );
      }
  }
  if (value.contactPoints !== undefined) {
    if (
      !isRecord(value.contactPoints) ||
      Object.keys(value.contactPoints).length > CHARACTER_ACTION_IDS.length
    )
      fail(`${path}.contactPoints`, "invalid_contact_points");
    else
      for (const [action, points] of Object.entries(value.contactPoints)) {
        if (!CHARACTER_ACTION_IDS.includes(action as CharacterActionId))
          fail(`${path}.contactPoints.${action}`, "invalid_character_action");
        validateDirectionPoints(
          points,
          `${path}.contactPoints.${action}`,
          fail,
        );
      }
  }
}
function validateDirectionPoints(
  value: unknown,
  path: string,
  fail: ValidationFailure,
  requireDown = false,
): void {
  if (
    !isRecord(value) ||
    Object.keys(value).length > 4 ||
    (requireDown && value.down === undefined)
  ) {
    fail(path, "invalid_direction_points");
    return;
  }
  for (const [direction, point] of Object.entries(value))
    if (!DIRECTIONS.includes(direction as Direction) || !validAnchor(point))
      fail(`${path}.${direction}`, "invalid_contact_point");
}
function validateLighting(
  value: unknown,
  path: string,
  fail: ValidationFailure,
): void {
  if (
    !isRecord(value) ||
    typeof value.enabled !== "boolean" ||
    typeof value.shadows !== "boolean" ||
    !["auto", "manual"].includes(value.mode as string) ||
    !["deep-night", "dawn", "morning", "noon", "afternoon", "evening"].includes(
      value.phase as string,
    ) ||
    ![
      "sunny",
      "partly-cloudy",
      "overcast",
      "light-rain",
      "heavy-rain",
      "light-snow",
      "heavy-snow",
    ].includes(value.weather as string) ||
    typeof value.weatherEffects !== "boolean"
  )
    fail(path, "invalid_lighting");
}
function actionHasAnimation(
  action: RoomAction,
  definition: FurnitureDefinition,
): boolean {
  return (
    (action.animationId !== undefined &&
      definition.animations[action.animationId] !== undefined) ||
    action.effects.some(
      (effect) =>
        effect.kind === "animate" &&
        definition.animations[effect.animationId] !== undefined,
    )
  );
}
function validateActionReferences(
  action: RoomAction,
  definition: FurnitureDefinition,
  points: ReadonlySet<string>,
  path: string,
  fail: ValidationFailure,
): void {
  if (
    (action.usePointId !== null && !points.has(action.usePointId)) ||
    action.usePointIds?.some((pointId) => !points.has(pointId))
  )
    fail(path, "missing_use_point");
  if (
    action.animationId !== undefined &&
    definition.animations[action.animationId] === undefined
  )
    fail(path, "missing_animation");
  for (const effect of action.effects)
    if (
      effect.kind === "animate" &&
      definition.animations[effect.animationId] === undefined
    )
      fail(path, "missing_animation");
}
function validateImage(
  value: unknown,
  path: string,
  fail: ValidationFailure,
): void {
  if (
    !isRecord(value) ||
    !integerBetween(value.width, 1, 2_048) ||
    !integerBetween(value.height, 1, 2_048)
  ) {
    fail(path, "invalid_image");
    return;
  }
  if (value.kind === "asset" && validId(value.assetRef)) return;
  if (
    value.kind === "atlas" &&
    typeof value.url === "string" &&
    /^\/pixel-room\/[A-Za-z0-9._/-]+$/.test(value.url) &&
    !value.url.includes("..") &&
    integerBetween(value.columns, 1, 256) &&
    integerBetween(value.rows, 1, 256) &&
    integerBetween(value.column, 0, Number(value.columns) - 1) &&
    integerBetween(value.row, 0, Number(value.rows) - 1) &&
    (value.preset === undefined ||
      (typeof value.preset === "string" &&
        OFFICIAL_IMAGE_PRESET_PATTERN.test(value.preset)))
  )
    return;
  if (
    value.kind === "builtin" &&
    validColor(value.color) &&
    validColor(value.accentColor) &&
    validColor(value.edgeColor) &&
    ["solid", "boards", "tiles", "woven", "tatami", "panels"].includes(
      value.pattern as string,
    )
  )
    return;
  fail(path, "invalid_image_source");
}
function validateAnimation(
  value: unknown,
  path: string,
  fail: ValidationFailure,
): void {
  if (
    !isRecord(value) ||
    !boundedArray(value.frames, 0, WORLD_MAX_ANIMATION_FRAMES) ||
    !integerBetween(value.frameDurationMs, 500, 10_000) ||
    typeof value.loop !== "boolean"
  ) {
    fail(path, "invalid_animation");
    return;
  }
  for (const [index, image] of value.frames.entries())
    validateImage(image, `${path}.frames.${index}`, fail);
  const frames = value.frames as ImageRef[];
  if (
    frames.some(
      (frame) =>
        frame.width !== frames[0]?.width || frame.height !== frames[0]?.height,
    )
  )
    fail(path, "inconsistent_frame_canvas");
  if (value.directions !== undefined) {
    if (
      !isRecord(value.directions) ||
      Object.keys(value.directions).length > 4
    ) {
      fail(`${path}.directions`, "invalid_directions");
      return;
    }
    for (const [direction, images] of Object.entries(value.directions)) {
      const framesPath = `${path}.directions.${direction}`;
      if (
        !DIRECTIONS.includes(direction as Direction) ||
        !boundedArray(images, 0, WORLD_MAX_ANIMATION_FRAMES)
      ) {
        fail(framesPath, "invalid_direction_frames");
        continue;
      }
      for (const [index, image] of images.entries())
        validateImage(image, `${framesPath}.${index}`, fail);
      const directionalFrames = images as ImageRef[];
      if (
        directionalFrames.some(
          (frame) =>
            frame.width !== directionalFrames[0]?.width ||
            frame.height !== directionalFrames[0]?.height,
        )
      )
        fail(framesPath, "inconsistent_frame_canvas");
    }
  }
}
function validateAnimations(
  value: unknown,
  path: string,
  fail: ValidationFailure,
): void {
  if (!isRecord(value) || Object.keys(value).length > 16) {
    fail(path, "invalid_animation_groups");
    return;
  }
  for (const [id, animation] of Object.entries(value)) {
    if (!validId(id)) fail(`${path}.${id}`, "invalid_animation_id");
    validateAnimation(animation, `${path}.${id}`, fail);
  }
}
function validateActions(
  value: unknown,
  path: string,
  fail: ValidationFailure,
): void {
  if (!boundedArray(value, 0, WORLD_MAX_ACTIONS)) {
    fail(path, "invalid_actions");
    return;
  }
  for (const [index, action] of value.entries()) {
    const actionPath = `${path}.${index}`;
    if (
      !isRecord(action) ||
      !validId(action.id) ||
      !visibleText(action.name, 40) ||
      !(action.usePointId === null || validId(action.usePointId)) ||
      !["state", "temporary", "using"].includes(action.duration as string) ||
      !boundedArray(action.effects, 1, 8)
    ) {
      fail(actionPath, "invalid_action");
      continue;
    }
    if (
      action.characterAction !== undefined &&
      !CHARACTER_ACTION_IDS.includes(
        action.characterAction as CharacterActionId,
      )
    )
      fail(actionPath, "invalid_character_action");
    if (
      action.characterDirection !== undefined &&
      action.characterDirection !== "auto" &&
      !DIRECTIONS.includes(action.characterDirection as Direction)
    )
      fail(actionPath, "invalid_character_direction");
    if (
      action.furnitureInFront !== undefined &&
      typeof action.furnitureInFront !== "boolean"
    )
      fail(actionPath, "invalid_occlusion");
    if (action.usePointIds !== undefined) {
      if (
        !boundedArray(action.usePointIds, 0, 16) ||
        !action.usePointIds.every(validId)
      )
        fail(actionPath, "invalid_use_point_ids");
      else checkUnique(action.usePointIds, `${actionPath}.usePointIds`, fail);
    }
    if (action.animationId !== undefined && !validId(action.animationId))
      fail(actionPath, "invalid_animation_id");
    let fixedEffects = 0;
    for (const effect of action.effects) {
      if (!isRecord(effect)) {
        fail(actionPath, "invalid_effect");
        continue;
      }
      if (
        effect.kind === "state" &&
        visibleText(effect.text, 80) &&
        POSES.includes(effect.pose as Pose)
      )
        continue;
      if (effect.kind === "content_view") {
        fixedEffects += 1;
        continue;
      }
      if (
        effect.kind === "content_add" &&
        ["text", "image", "web"].includes(effect.contentKind as string)
      ) {
        fixedEffects += 1;
        continue;
      }
      if (effect.kind === "shortcut" && validId(effect.bindingId)) {
        fixedEffects += 1;
        continue;
      }
      if (effect.kind === "animate" && validId(effect.animationId)) continue;
      fail(actionPath, "unknown_or_invalid_effect");
    }
    if (fixedEffects > 1) fail(actionPath, "multiple_fixed_effects");
  }
}
export function validContent(
  value: unknown,
  allowLegacyLongText = false,
): value is WorldContent {
  if (!isRecord(value)) return false;
  if (value.kind === "text")
    return (
      typeof value.text === "string" &&
      Array.from(value.text).length <=
        (allowLegacyLongText ? 16_384 : WORLD_MAX_CONTENT_CHARS) &&
      !UNSAFE_CONTENT_CONTROLS.test(value.text)
    );
  if (value.kind === "web")
    return (
      typeof value.url === "string" &&
      normalizeContentUrl(value.url) !== null &&
      visibleText(value.title, 128)
    );
  if (
    !["image", "audio", "video"].includes(value.kind as string) ||
    !validId(value.assetRef) ||
    !visibleText(value.displayName, 128) ||
    typeof value.mimeType !== "string"
  )
    return false;
  if (value.kind === "image")
    return ["image/png", "image/jpeg", "image/webp", "image/gif"].includes(
      value.mimeType,
    );
  return (
    value.mimeType.startsWith(`${value.kind}/`) &&
    /^[a-z]+\/[A-Za-z0-9!#$&^_.+-]{1,96}$/.test(value.mimeType)
  );
}
function checkUnique(
  values: ReadonlyArray<string>,
  path: string,
  fail: ValidationFailure,
): void {
  if (new Set(values).size !== values.length) fail(path, "duplicate_id");
}
function validFootprint(value: unknown): boolean {
  return (
    isRecord(value) &&
    integerBetween(value.columns, 1, 16) &&
    integerBetween(value.rows, 1, 16)
  );
}
function validAnchor(value: unknown): boolean {
  return (
    isRecord(value) &&
    typeof value.x === "number" &&
    Number.isFinite(value.x) &&
    value.x >= 0 &&
    value.x <= 1 &&
    typeof value.y === "number" &&
    Number.isFinite(value.y) &&
    value.y >= 0 &&
    value.y <= 1
  );
}
function validGridPoint(
  value: unknown,
  allowNegative = false,
): value is GridPoint {
  return (
    isRecord(value) &&
    integerBetween(value.column, allowNegative ? -64 : 0, 63) &&
    integerBetween(value.row, allowNegative ? -64 : 0, 63)
  );
}
function validId(value: unknown): value is string {
  return typeof value === "string" && ID_PATTERN.test(value);
}
function validContentTimestamp(value: unknown): boolean {
  if (typeof value !== "string" || value.length !== 24) return false;
  const parsed = Date.parse(value);
  return Number.isFinite(parsed) && new Date(parsed).toISOString() === value;
}
function visibleText(value: unknown, maximum: number): value is string {
  return (
    typeof value === "string" &&
    value.trim().length > 0 &&
    Array.from(value).length <= maximum &&
    !UNSAFE_LABEL_CONTROLS.test(value)
  );
}
function validColor(value: unknown): boolean {
  return typeof value === "string" && /^#[A-Fa-f0-9]{6}$/.test(value);
}
function integerBetween(
  value: unknown,
  minimum: number,
  maximum: number,
): value is number {
  return (
    typeof value === "number" &&
    Number.isSafeInteger(value) &&
    value >= minimum &&
    value <= maximum
  );
}
function numberBetween(
  value: unknown,
  minimum: number,
  maximum: number,
): value is number {
  return (
    typeof value === "number" &&
    Number.isFinite(value) &&
    value >= minimum &&
    value <= maximum
  );
}
function nonNegativeInteger(value: unknown): value is number {
  return integerBetween(value, 0, Number.MAX_SAFE_INTEGER);
}
function positiveInteger(value: unknown): value is number {
  return integerBetween(value, 1, Number.MAX_SAFE_INTEGER);
}
function boundedArray(
  value: unknown,
  minimum: number,
  maximum: number,
): value is unknown[] {
  return (
    Array.isArray(value) && value.length >= minimum && value.length <= maximum
  );
}
function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}
