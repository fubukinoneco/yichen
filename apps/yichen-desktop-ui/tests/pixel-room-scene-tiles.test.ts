import assert from "node:assert/strict";
import test from "node:test";
import {
  applySceneMap,
  sceneImage,
  tileId,
  tileKind,
  withMapTileImage,
  withSceneTiles,
  worldToScene,
} from "../src/modules/pixel-room/scene-world.js";
import {
  createDefaultWorld,
  type ImageRef,
  type RoomMap,
  type TileDefinition,
  validateWorld,
  WORLD_MAX_DEFINITIONS,
  type World,
} from "../src/modules/pixel-room/world-model.js";

function image(id: number): ImageRef {
  return {
    kind: "asset",
    assetRef: `pra_${id.toString(16).padStart(32, "0")}`,
    width: 40,
    height: 24,
  };
}

function fixture(): World {
  const base = withSceneTiles(createDefaultWorld("workspace"));
  function map(id: string, personal: boolean): RoomMap {
    return {
      id,
      name: id,
      ownership: personal
        ? { kind: "personal", ownerId: "workspace" }
        : { kind: "public" },
      columns: 4,
      rows: 4,
      tiles: Array.from({ length: 16 }, (_, index) => ({
        definitionId: tileId("wood"),
        walkableOverride: index === 0 ? false : index === 1 ? true : null,
      })),
      furniture: [],
      portals: [],
      entry: { column: 1, row: 1 },
    };
  }
  return {
    ...base,
    tileDefinitions: base.tileDefinitions.map((definition) =>
      definition.id === tileId("wood")
        ? { ...definition, image: image(1) }
        : definition,
    ),
    maps: [map("public", false), map("private", true), map("neighbor", true)],
  };
}

function replaceImage(
  world: World,
  mapId: string,
  kind: "wood" | "grass",
  id: number,
): World {
  const imported = image(id);
  return withMapTileImage(
    world,
    mapId,
    kind,
    sceneImage(imported),
    new Map([[sceneImage(imported), imported]]),
  );
}

function definitionAt(
  world: World,
  mapId: string,
  index: number,
): TileDefinition {
  const cell = world.maps.find((map) => map.id === mapId)!.tiles[index]!;
  return world.tileDefinitions.find(
    (definition) => definition.id === cell.definitionId,
  )!;
}

function imagesFor(world: World, mapId: string) {
  const images = worldToScene(world, mapId).tileImages;
  assert.ok(images);
  return images;
}

test("changing a private floor forks shared definitions and reuses the local palette", () => {
  const world = fixture(),
    snapshot = structuredClone(world);
  const changed = replaceImage(world, "private", "wood", 2);
  assert.deepEqual(world, snapshot);
  assert.equal(changed.maps[0], world.maps[0]);
  assert.equal(changed.maps[2], world.maps[2]);
  for (const original of world.tileDefinitions)
    assert.deepEqual(
      changed.tileDefinitions.find((tile) => tile.id === original.id),
      original,
    );
  assert.notEqual(definitionAt(changed, "private", 0).id, tileId("wood"));
  assert.deepEqual(definitionAt(changed, "private", 0).image, image(2));
  assert.deepEqual(
    changed.maps[1]!.tiles.map((tile) => tile.walkableOverride),
    world.maps[1]!.tiles.map((tile) => tile.walkableOverride),
  );
  const replaced = replaceImage(changed, "private", "wood", 3);
  assert.equal(replaced.tileDefinitions.length, changed.tileDefinitions.length);
  assert.deepEqual(definitionAt(replaced, "private", 0).image, image(3));
  assert.deepEqual(validateWorld(replaced).issues, []);
});

test("active-map image projection and reset never leak another map's palette", () => {
  const changed = replaceImage(
    replaceImage(fixture(), "private", "wood", 2),
    "public",
    "wood",
    3,
  );
  assert.equal(
    imagesFor(changed, "private").wood,
    sceneImage(image(2)),
  );
  assert.equal(
    imagesFor(changed, "public").wood,
    sceneImage(image(3)),
  );
  assert.equal(
    imagesFor(changed, "neighbor").wood,
    sceneImage(image(1)),
  );
  const reset = withMapTileImage(changed, "private", "wood");
  assert.equal(imagesFor(reset, "private").wood, undefined);
  assert.equal(
    imagesFor(reset, "public").wood,
    sceneImage(image(3)),
  );
  assert.equal(
    imagesFor(reset, "neighbor").wood,
    sceneImage(image(1)),
  );
  assert.equal(reset.maps[0], changed.maps[0]);
  assert.deepEqual(validateWorld(reset).issues, []);
});

test("image edits preserve custom tile identities, collision variants and animation metadata", () => {
  const base = fixture();
  const common = base.tileDefinitions.find(
    (tile) => tile.id === tileId("wood"),
  )!;
  const shared: TileDefinition = {
    ...common,
    id: "custom:oak",
    version: 5,
    name: "Blocking floor",
    walkable: false,
    animations: {
      saved: { frames: [image(4)], frameDurationMs: 700, loop: true },
    },
  };
  const own: TileDefinition = {
    ...shared,
    id: "custom:oak_private",
    layer: "overlay",
  };
  const stone: TileDefinition = {
    ...common,
    id: "custom:stone",
    walkable: false,
  };
  const world: World = {
    ...base,
    tileDefinitions: [...base.tileDefinitions, shared, own, stone],
    maps: base.maps.map((map) => ({
      ...map,
      tiles: map.tiles.map((tile, index) =>
        index === 2
          ? { ...tile, definitionId: shared.id }
          : map.id === "private" && index === 3
            ? { ...tile, definitionId: own.id }
            : map.id === "private" && index === 4
              ? { ...tile, definitionId: stone.id }
              : tile,
      ),
    })),
  };
  const changed = replaceImage(world, "private", "wood", 2);
  const cloned = definitionAt(changed, "private", 2);
  assert.notEqual(cloned.id, shared.id);
  assert.deepEqual(cloned, { ...shared, id: cloned.id, image: image(2) });
  assert.deepEqual(definitionAt(changed, "public", 2), shared);
  assert.deepEqual(definitionAt(changed, "private", 3), {
    ...own,
    image: image(2),
  });
  assert.deepEqual(definitionAt(changed, "private", 4), stone);
  const scene = worldToScene(changed, "private");
  const roundtrip = applySceneMap(changed, {
    ...scene.maps[1]!,
    name: "Renamed",
  });
  assert.deepEqual(roundtrip.maps[1]!.tiles, changed.maps[1]!.tiles);
  assert.deepEqual(roundtrip.tileDefinitions, changed.tileDefinitions);
  assert.deepEqual(validateWorld(roundtrip).issues, []);
});

test("an unused local image survives reload and is used by newly painted cells", () => {
  const changed = replaceImage(fixture(), "private", "grass", 2);
  assert.equal(
    changed.maps[1]!.tiles.some(
      (tile) =>
        tileKind(
          changed.tileDefinitions.find(
            (definition) => definition.id === tile.definitionId,
          ),
        ) === "grass",
    ),
    false,
  );
  const reloaded = structuredClone(changed);
  const scene = worldToScene(reloaded, "private");
  assert.ok(scene.tileImages);
  assert.equal(scene.tileImages.grass, sceneImage(image(2)));
  assert.equal(imagesFor(reloaded, "public").grass, undefined);
  const map = scene.maps[1]!;
  const painted = applySceneMap(reloaded, {
    ...map,
    tiles: map.tiles.map((kind, index) => (index === 2 ? "grass" : kind)),
  });
  assert.notEqual(definitionAt(painted, "private", 2).id, tileId("grass"));
  assert.deepEqual(definitionAt(painted, "private", 2).image, image(2));
  assert.equal(painted.maps[0], reloaded.maps[0]);
  assert.deepEqual(validateWorld(painted).issues, []);
});

test("a foreign map cannot alter an unused palette by reusing its definition", () => {
  const base = replaceImage(fixture(), "private", "grass", 2);
  const original = base.tileDefinitions.find(
    (definition) =>
      sceneImage(definition.image) === sceneImage(image(2)),
  )!;
  const world = {
    ...base,
    maps: base.maps.map((map) =>
      map.id === "public"
        ? {
            ...map,
            tiles: map.tiles.map((tile, index) =>
              index === 2
                ? {
                    ...tile,
                    definitionId: original.id,
                  }
                : tile,
            ),
          }
        : map,
    ),
  };
  assert.equal(
    imagesFor(world, "private").grass,
    sceneImage(image(2)),
  );
  const changed = replaceImage(world, "public", "grass", 3);
  assert.deepEqual(
    changed.tileDefinitions.find((tile) => tile.id === original.id),
    original,
  );
  assert.equal(
    imagesFor(changed, "private").grass,
    sceneImage(image(2)),
  );
  assert.equal(
    imagesFor(changed, "public").grass,
    sceneImage(image(3)),
  );
  const repeated = replaceImage(changed, "public", "grass", 4);
  assert.equal(repeated.tileDefinitions.length, changed.tileDefinitions.length);
  assert.deepEqual(validateWorld(repeated).issues, []);
});

test("full native definition budgets reject a local fork without mutating the world", () => {
  const base = fixture(),
    template = base.tileDefinitions[0]!;
  const world = {
    ...base,
    tileDefinitions: [
      ...base.tileDefinitions,
      ...Array.from(
        { length: WORLD_MAX_DEFINITIONS - base.tileDefinitions.length },
        (_, index) => ({
          ...template,
          id: `unreferenced:${index}`,
        }),
      ),
    ],
  };
  const snapshot = structuredClone(world);
  assert.throws(() => replaceImage(world, "private", "wood", 2), /上限/);
  assert.deepEqual(world, snapshot);
});

test("128-character room IDs produce bounded, distinct tile scopes without misclassifying kind", () => {
  const base = fixture();
  const first = `grass-water-${"a".repeat(115)}x`,
    second = `grass-water-${"a".repeat(115)}y`;
  assert.equal(first.length, 128);
  const world = {
    ...base,
    maps: base.maps.map((map, index) => ({
      ...map,
      id: index === 1 ? first : index === 2 ? second : map.id,
    })),
  };
  const changed = replaceImage(
    replaceImage(world, first, "wood", 2),
    second,
    "wood",
    3,
  );
  assert.notEqual(
    definitionAt(changed, first, 0).id,
    definitionAt(changed, second, 0).id,
  );
  for (const tile of changed.tileDefinitions)
    assert.match(tile.id, /^[A-Za-z0-9._:-]{1,128}$/);
  assert.equal(tileKind(definitionAt(changed, first, 0)), "wood");
  assert.equal(
    imagesFor(changed, first).wood,
    sceneImage(image(2)),
  );
  assert.equal(
    imagesFor(changed, second).wood,
    sceneImage(image(3)),
  );
  assert.deepEqual(validateWorld(changed).issues, []);
});
