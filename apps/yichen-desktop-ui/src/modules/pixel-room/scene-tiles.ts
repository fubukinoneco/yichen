import type { TileKind } from "./scene/types.js";
import type {
  ImageRef,
  RoomMap,
  TileDefinition,
  World,
} from "./world-model.js";
import { WORLD_MAX_DEFINITIONS } from "./world-model.js";

const TILE_KINDS: ReadonlyArray<TileKind> = [
  "wood",
  "grass",
  "stone",
  "wall",
  "water",
  "flower",
  "sand",
];

export function tileKind(definition: TileDefinition | undefined): TileKind {
  if (definition?.layer === "wall") return "wall";
  const id = definition?.id ?? "";
  const named =
    /^scene\.(wood|grass|stone|wall|water|flower|sand)(?:$|[.:])/.exec(id);
  if (named) return named[1] as TileKind;
  if (/grass/.test(id)) return "grass";
  if (/water/.test(id)) return "water";
  if (/sand/.test(id)) return "sand";
  if (/flower/.test(id)) return "flower";
  if (/stone|tile/.test(id)) return "stone";
  return "wood";
}

export const tileId = (kind: TileKind): string => `scene.${kind}`;

function defaultTile(kind: TileKind): TileDefinition {
  return {
    id: tileId(kind),
    version: 1,
    name: kind,
    walkable: kind !== "wall" && kind !== "water",
    layer: kind === "wall" ? "wall" : "ground",
    animations: {},
    image: {
      kind: "builtin",
      color: kind === "grass" ? "#8ca979" : "#cbb58b",
      accentColor: "#d8cbaa",
      edgeColor: "#83755e",
      pattern: "solid",
      width: 24,
      height: 24,
    },
  };
}

export function withSceneTiles(world: World): World {
  const additions = TILE_KINDS.filter(
    (kind) => !world.tileDefinitions.some((tile) => tile.id === tileId(kind)),
  ).map(defaultTile);
  return additions.length
    ? { ...world, tileDefinitions: [...world.tileDefinitions, ...additions] }
    : world;
}

function mapToken(mapId: string): string {
  if (mapId.length <= 72) return `id:${mapId}`;
  // IDs are bounded to 128 characters. Long scope aliases are collision-checked before writes.
  let first = 2_166_136_261,
    second = 3_332_967_543;
  for (let index = 0; index < mapId.length; index++) {
    const character = mapId.charCodeAt(index);
    first = Math.imul(first ^ character, 16_777_619);
    second = Math.imul(second ^ character, 16_777_619);
  }
  return `long:${(first >>> 0).toString(16).padStart(8, "0")}${(second >>> 0).toString(16).padStart(8, "0")}:${mapId.slice(0, 48)}`;
}

function paletteId(mapId: string, kind: TileKind): string {
  return `${tileId(kind)}.map.${mapToken(mapId)}.palette`;
}

function foreignDefinitions(world: World, mapId: string): ReadonlySet<string> {
  const foreign = new Set(
    world.maps.flatMap((map) =>
      map.id === mapId ? [] : map.tiles.map((tile) => tile.definitionId),
    ),
  );
  const scopes = world.maps
    .filter((map) => map.id !== mapId)
    .flatMap((map) => TILE_KINDS.map((kind) => paletteId(map.id, kind)));
  // Unused palettes still belong to their source map and may be painted later.
  for (const definition of world.tileDefinitions)
    if (
      scopes.some(
        (scope) =>
          definition.id === scope ||
          (definition.id.startsWith(`${scope}.`) &&
            /^(?:\d+|variant(?:\.\d+)?)$/.test(
              definition.id.slice(scope.length + 1),
            )),
      )
    )
      foreign.add(definition.id);
  return foreign;
}

function localPalette(
  world: World,
  mapId: string,
  kind: TileKind,
  foreign?: ReadonlySet<string>,
): TileDefinition | undefined {
  const baseId = paletteId(mapId, kind);
  if (
    world.maps.some(
      (map) => map.id !== mapId && mapToken(map.id) === mapToken(mapId),
    )
  )
    return undefined;
  for (let index = world.tileDefinitions.length - 1; index >= 0; index--) {
    const definition = world.tileDefinitions[index]!;
    if (
      !foreign?.has(definition.id) &&
      (definition.id === baseId ||
        (definition.id.startsWith(`${baseId}.`) &&
          /^\d+$/.test(definition.id.slice(baseId.length + 1))))
    )
      return definition;
  }
  return undefined;
}

/** The scene renders one map at a time; an unused local palette also survives later painting. */
export function mapTilePalette(
  world: World,
  map: RoomMap,
  purpose: "view" | "paint" = "view",
): ReadonlyMap<TileKind, TileDefinition> {
  const definitions = new Map(
    world.tileDefinitions.map((tile) => [tile.id, tile]),
  );
  const palette = new Map<TileKind, TileDefinition>();
  if (purpose === "view")
    for (const tile of map.tiles) {
      const definition = definitions.get(tile.definitionId);
      if (definition && !palette.has(tileKind(definition)))
        palette.set(tileKind(definition), definition);
    }
  for (const kind of TILE_KINDS) {
    const local = localPalette(world, map.id, kind);
    const definition =
      local ?? palette.get(kind) ?? definitions.get(tileId(kind));
    if (definition) palette.set(kind, definition);
  }
  return palette;
}

function unusedId(
  baseId: string,
  definitions: ReadonlyMap<string, TileDefinition>,
): string {
  if (!definitions.has(baseId)) return baseId;
  for (let suffix = 1; ; suffix++) {
    const candidate = `${baseId}.${suffix}`;
    if (!definitions.has(candidate)) return candidate;
  }
}

/** Copy-on-write definitions protect every other map, even when the editor can also edit it. */
export function withMapTileDefinitionImage(
  world: World,
  mapId: string,
  kind: TileKind,
  image?: ImageRef,
  immutableDefinitions = false,
): World {
  const map = world.maps.find((item) => item.id === mapId);
  if (!map) throw new Error("空间不存在");
  if (
    world.maps.some(
      (item) => item.id !== mapId && mapToken(item.id) === mapToken(mapId),
    )
  )
    throw new Error("空间地块标识冲突，未修改任何地块");
  const source = withSceneTiles(world);
  const definitions = new Map(
    source.tileDefinitions.map((tile) => [tile.id, tile]),
  );
  const foreign = foreignDefinitions(source, mapId);
  const previous = localPalette(source, mapId, kind, foreign);
  const baseId = paletteId(mapId, kind);
  const palette: TileDefinition = {
    ...(previous ?? definitions.get(tileId(kind))!),
    id: immutableDefinitions ? unusedId(baseId, definitions) : previous?.id ?? unusedId(baseId, definitions),
    image: image ?? defaultTile(kind).image,
  };
  definitions.set(palette.id, palette);
  const replacements = new Map<string, string>();
  const tiles = map.tiles.map((tile) => {
    const definition = definitions.get(tile.definitionId);
    if (!definition || tileKind(definition) !== kind) return tile;
    let replacement = replacements.get(definition.id);
    if (!replacement) {
      if (definition.id === tileId(kind) || definition.id === previous?.id) replacement = palette.id;
      else if (foreign.has(definition.id) || immutableDefinitions) {
        replacement = unusedId(`${baseId}.variant`, definitions);
        definitions.set(replacement, {
          ...definition,
          id: replacement,
          image: palette.image,
        });
      } else {
        replacement = definition.id;
        definitions.set(replacement, { ...definition, image: palette.image });
      }
      replacements.set(definition.id, replacement);
    }
    return replacement === tile.definitionId
      ? tile
      : { ...tile, definitionId: replacement };
  });
  if (definitions.size > WORLD_MAX_DEFINITIONS)
    throw new Error("地块定义已达上限，未修改任何地块");
  return {
    ...source,
    tileDefinitions: [...definitions.values()],
    maps: source.maps.map((item) =>
      item.id === mapId ? { ...item, tiles } : item,
    ),
  };
}
