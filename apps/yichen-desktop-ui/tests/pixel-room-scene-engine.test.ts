import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import test from "node:test";
import {
  AnimationScheduler,
  DIRECTIONS,
  parseAnimationAsset,
} from "../src/modules/pixel-room/scene/animation.js";
import type {
  SceneAssetLease,
  SceneAssetPort,
} from "../src/modules/pixel-room/scene/asset-runtime.js";
import { SceneAssetRuntime } from "../src/modules/pixel-room/scene/asset-runtime.js";
import { mapCharacterImages } from "../src/modules/pixel-room/scene/character-assets.js";
import {
  applyCharacter,
  DEFAULT_CHARACTER_ID,
  getCharacterLibrary,
  resolveAvatarCharacter,
  selectCharacter,
} from "../src/modules/pixel-room/scene/characters.js";
import {
  actorArtDepth,
  furnitureDepth,
} from "../src/modules/pixel-room/scene/furniture-depth.js";
import { furnitureStaticVisual } from "../src/modules/pixel-room/scene/furniture-visual.js";
import {
  definitionFor,
  findPath,
  furnitureAt,
  paintTile,
  walkable,
} from "../src/modules/pixel-room/scene/model.js";
import { createRoomPreset } from "../src/modules/pixel-room/scene/preset.js";
import { planFurnitureUse } from "../src/modules/pixel-room/scene/runtime.js";
import {
  layoutSpeechBubbles,
  projectSpriteBody,
  speechBoxSize,
} from "../src/modules/pixel-room/scene/screen-space.js";
import type {
  Actor,
  Avatar,
  CharacterDefinition,
  Furniture,
  FurnitureDefinition,
  RoomMap,
  SceneDocument,
} from "../src/modules/pixel-room/scene/types.js";
import { ACTOR_ACTIONS } from "../src/modules/pixel-room/scene/types.js";
import { characterContactOffset } from "../src/modules/pixel-room/scene/use-point-alignment.js";
import {
  outdoorCellIndexes,
  WEATHER_FRAME_MS,
  WEATHER_FRAMES,
} from "../src/modules/pixel-room/scene/weather.js";
import {
  buildWindowLightPlans,
  WINDOW_SUN_STYLE,
  windowFloorVisible,
} from "../src/modules/pixel-room/scene/window-light.js";

function sample(): {
  document: SceneDocument;
  map: RoomMap;
  chair: Furniture;
  definition: FurnitureDefinition;
  actor: Actor;
} {
  const definition: FurnitureDefinition = {
    id: "chair",
    name: "Chair",
    image: "art:furniture:chair:down",
    width: 1,
    height: 1,
    renderHeight: 2,
    blocking: true,
    capacity: 1,
    usePoints: [
      { id: "seat", label: "Seat", positions: { down: { x: 0.5, y: 0.64 } } },
    ],
    actions: [
      { id: "sit", label: "Sit", kind: "status", characterAction: "sit" },
    ],
    frames: [],
    frameMs: 1000,
  };
  const chair: Furniture = {
    id: "seat-1",
    definitionId: "chair",
    x: 2,
    y: 2,
    contents: [],
  };
  const map: RoomMap = {
    id: "room",
    name: "Room",
    width: 6,
    height: 6,
    ownerId: "public",
    outdoor: false,
    tiles: Array(36).fill("wood"),
    furniture: [chair],
    portals: [],
  };
  const document: SceneDocument = {
    version: 1,
    maps: [map],
    definitions: [definition],
    avatars: [],
    settings: { animations: true, weakNetwork: false, zoom: 1, spriteScale: 1 },
  };
  const actor: Actor = {
    id: "member:arbitrary-user",
    mapId: map.id,
    position: { x: 0, y: 2 },
    direction: "right",
    status: "",
  };
  return { document, map, chair, definition, actor };
}

test("new preset contains approved geometry and appearances, not identities, chat or demo modules", () => {
  const document = createRoomPreset("actual-owner");
  assert.deepEqual(document.avatars, []);
  assert.equal(document.characters?.length, 8);
  assert.equal(document.maps.length, 4);
  assert.ok(
    document.maps
      .filter((map) => map.ownerId !== "public")
      .every((map) => map.ownerId === "actual-owner"),
  );
  const privateMaps = document.maps.filter((map) => map.ownerId !== "public");
  assert.ok(privateMaps.every((map) => map.portals.length === 0));
  assert.ok(
    document.maps
      .filter((map) => map.ownerId === "public")
      .every((map) =>
        map.portals.every((portal) =>
          document.maps.some(
            (target) =>
              target.id === portal.targetMapId && target.ownerId === "public",
          ),
        ),
      ),
  );
  assert.ok(
    document.maps.every((map) =>
      map.tiles.some((_, index) =>
        walkable(document, map, {
          x: index % map.width,
          y: Math.floor(index / map.width),
        }),
      ),
    ),
  );
  assert.ok(
    document.maps.every(
      (map) =>
        map.tiles.length === map.width * map.height &&
        map.furniture.every((item) => item.contents.length === 0),
    ),
  );
  for (const definition of document.definitions) {
    assert.match(definition.image, /^(art|anim):furniture:/);
    for (const action of definition.actions)
      if (action.kind === "module") assert.equal(action.module, undefined);
    if (definition.defaultAnimationActionId)
      for (const direction of DIRECTIONS) {
        const clip = definition.actions.find(
          (action) => action.id === definition.defaultAnimationActionId,
        )?.animation;
        const first = (clip?.directions?.[direction] ?? clip?.frames)?.[0];
        assert.equal(furnitureStaticVisual(definition, direction).image, first);
      }
  }
});

test("all eight builtins have actual four-direction standard-action frames under the formal resource root", () => {
  const characters = getCharacterLibrary({});
  assert.equal(characters.length, 8);
  const checked = new Set<string>();
  for (const character of characters) {
    for (const action of ACTOR_ACTIONS)
      for (const direction of DIRECTIONS) {
        const frames = character.animations?.[action]?.directions?.[direction];
        assert.ok(
          frames && frames.length >= 1 && frames.length <= 10,
          `${character.id}:${action}:${direction}`,
        );
        if (action === "idle")
          assert.equal(character.directionImages?.[direction], frames[0]);
        for (const source of frames) {
          assert.match(source, /^\/pixel-room\/v3\/characters\/frames\//);
          if (checked.has(source)) continue;
          checked.add(source);
          const file = resolve(
            "apps/yichen-desktop-ui/public",
            source.slice(1),
          );
          assert.ok(existsSync(file), source);
          const bytes = readFileSync(file);
          assert.equal(bytes.readUInt32BE(16), 128, source);
          assert.equal(bytes.readUInt32BE(20), 128, source);
        }
      }
  }
});

test("arbitrary actor IDs resolve real default appearances without constructing fake participants", () => {
  const avatar: Avatar = {
    id: "member:any-existing-id",
    name: "Actual member",
    sprite: "member:any-existing-id",
    accent: "#123456",
  };
  assert.equal(
    resolveAvatarCharacter(avatar).characterId,
    DEFAULT_CHARACTER_ID,
  );
  assert.equal(
    parseAnimationAsset("anim:actor:member:any-existing-id:walk:left:3")?.id,
    avatar.id,
  );
  assert.equal(parseAnimationAsset("anim:furniture:unapproved:left:0"), null);
  const custom: CharacterDefinition = {
    id: "custom",
    name: "Custom",
    image: "asset:one",
    canvasSize: { width: 64, height: 128 },
  };
  const equipped = applyCharacter(
    { ...avatar, canvasSize: { width: 256, height: 32 } },
    custom,
  );
  assert.deepEqual(equipped.canvasSize, { width: 64, height: 128 });
  assert.equal(
    selectCharacter(equipped, DEFAULT_CHARACTER_ID).canvasSize,
    undefined,
  );
  assert.deepEqual(characterContactOffset(equipped, "idle", "down", 64), {
    x: 32,
    y: 64,
  });
});

test("portable character adoption deduplicates references and keeps contacts and canvas metadata", async () => {
  const character: CharacterDefinition = {
    id: "custom",
    name: "Custom",
    image: "png-A",
    directionImages: { down: "png-A", left: "png-B" },
    animations: {
      idle: {
        frames: ["png-A"],
        directions: { down: ["png-A"], left: ["png-B"] },
        frameMs: 1000,
        playback: "loop",
      },
    },
    canvasSize: { width: 64, height: 128 },
    contactPoints: { idle: { down: { x: 0.5, y: 0.95 } } },
  };
  const calls: string[] = [];
  const mapped = await mapCharacterImages(character, async (source) => {
    calls.push(source);
    return `asset:${source}`;
  });
  assert.deepEqual(calls, ["png-A", "png-B"]);
  assert.equal(mapped.image, "asset:png-A");
  assert.equal(mapped.animations?.idle?.frames[0], mapped.image);
  assert.deepEqual(mapped.contactPoints, character.contactPoints);
  assert.deepEqual(mapped.canvasSize, character.canvasSize);
  assert.equal(character.image, "png-A");
});

test("asset refs are provider-local, close cancels work and late leases are released", async () => {
  let reads = 0,
    releases = 0;
  const lease = (): SceneAssetLease => ({
    src: `blob:read-${++reads}`,
    width: 32,
    height: 32,
    release: () => {
      releases++;
    },
  });
  const port: SceneAssetPort = { scope: "room-A", open: async () => lease() };
  const first = new SceneAssetRuntime(port),
    second = new SceneAssetRuntime({ ...port, scope: "room-B" });
  const [one, same, other] = await Promise.all([
    first.open("same-id"),
    first.open("same-id"),
    second.open("same-id"),
  ]);
  assert.equal(one, same);
  assert.notEqual(one.src, other.src);
  assert.notEqual(first.cacheId, second.cacheId);
  first.dispose();
  first.dispose();
  second.dispose();
  assert.equal(releases, 2);
  assert.equal(first.snapshot().assetLeases, 0);
  await assert.rejects(first.open("new"), /scene_closed/);
  let finish!: (lease: SceneAssetLease) => void;
  const late = new SceneAssetRuntime({
    scope: "late",
    open: () =>
      new Promise((resolve) => {
        finish = resolve;
      }),
  });
  const pending = late.open("pending");
  await Promise.resolve();
  late.dispose();
  finish(lease());
  await assert.rejects(pending);
  assert.equal(releases, 3);
  late.activate();
  assert.equal(late.signal.aborted, false);
  late.dispose();
  let cleaned = 0;
  const failingRelease = new SceneAssetRuntime({
    scope: "cleanup",
    open: async (ref) => ({
      src: `blob:${ref}`,
      width: 32,
      height: 32,
      release: () => {
        cleaned++;
        if (ref === "first") throw new Error("host release failed");
      },
    }),
  });
  await failingRelease.open("first");
  await failingRelease.open("second");
  assert.doesNotThrow(() => failingRelease.dispose());
  assert.equal(cleaned, 2);
  assert.equal(failingRelease.snapshot().assetRequests, 0);
  assert.equal(failingRelease.snapshot().assetLeases, 0);
});

test("invalid asset metadata releases the returned lease rather than retaining it", async () => {
  let released = false;
  const runtime = new SceneAssetRuntime({
    scope: "invalid",
    open: async () => ({
      src: "blob:image",
      width: 0,
      height: 128,
      release: () => {
        released = true;
      },
    }),
  });
  await assert.rejects(runtime.open("bad"), /scene_invalid_image/);
  assert.equal(released, true);
  assert.equal(runtime.snapshot().assetLeases, 0);
  runtime.dispose();
});

test("static states create no timer and changing sprites share one cancellable deadline", () => {
  let now = 0,
    id = 0;
  const timers = new Map<number, { due: number; callback: () => void }>();
  const scheduler = new AnimationScheduler({
    now: () => now,
    schedule: (callback, delay) => {
      const key = ++id;
      timers.set(key, { due: now + delay, callback });
      return key;
    },
    cancel: (handle) => {
      timers.delete(handle as number);
    },
  });
  scheduler.subscribe(0, 1000, "loop", () => {});
  scheduler.subscribe(1, 1000, "loop", () => {});
  assert.equal(timers.size, 0);
  let frames = 0;
  const release = scheduler.subscribe(4, 1000, "loop", () => {
    frames++;
  });
  scheduler.subscribe(6, 1500, "loop", () => {});
  assert.equal(timers.size, 1);
  const [key, timer] = [...timers.entries()][0]!;
  timers.delete(key);
  now = timer.due;
  timer.callback();
  assert.equal(frames, 1);
  assert.equal(timers.size, 1);
  scheduler.setPaused(true);
  assert.equal(timers.size, 0);
  scheduler.setPaused(false);
  assert.equal(timers.size, 1);
  release();
  scheduler.dispose();
  assert.equal(timers.size, 0);
  assert.equal(scheduler.getDiagnostics().subscriptions, 0);
});

test("furniture use invokes the formal route port and rejects already occupied points", () => {
  const { document, map, chair, definition, actor } = sample();
  let calls = 0;
  const route = (
    _document: SceneDocument,
    _map: RoomMap,
    start: { x: number; y: number },
    end: { x: number; y: number },
  ) => {
    calls++;
    assert.deepEqual(start, actor.position);
    return [end];
  };
  const plan = planFurnitureUse(
    document,
    map,
    [actor],
    actor.id,
    chair,
    definition.actions[0]!,
    undefined,
    () => 0,
    undefined,
    route,
  );
  assert.ok(calls > 0);
  assert.equal(plan.usePointId, "seat");
  assert.deepEqual(plan.position, { x: 2, y: 2 });
  assert.equal(plan.pose, "sitting");
  assert.deepEqual(plan.route, [{ x: 1, y: 2 }]);
  const other: Actor = {
    ...actor,
    id: "member:other",
    position: plan.position,
    seatId: chair.id,
    usePointId: "seat",
    usingFurnitureId: chair.id,
  };
  assert.throws(
    () =>
      planFurnitureUse(
        document,
        map,
        [actor, other],
        actor.id,
        chair,
        definition.actions[0]!,
        undefined,
        () => 0,
        undefined,
        route,
      ),
    /空间/,
  );
  assert.equal(findPath(document, map, actor.position, { x: 1, y: 2 }), null);
  assert.equal(walkable(document, map, { x: 2, y: 2 }), false);
  assert.throws(
    () => paintTile(document, map.id, { x: 2, y: 2 }, "water"),
    /家具/,
  );
});

test("sun beams have time-dependent angles, wall occlusion and exterior weather stays outside", () => {
  const document = createRoomPreset();
  const map = document.maps[0]!;
  const definitions = new Map(
    document.definitions.map((definition) => [definition.id, definition]),
  );
  const morning = buildWindowLightPlans(map, definitions, "morning");
  const afternoon = buildWindowLightPlans(map, definitions, "afternoon");
  const evening = buildWindowLightPlans(map, definitions, "evening");
  assert.ok(morning.length > 0 && afternoon.length > 0 && evening.length > 0);
  assert.ok(
    WINDOW_SUN_STYLE.morning.drift > 0 && WINDOW_SUN_STYLE.afternoon.drift < 0,
  );
  assert.deepEqual(buildWindowLightPlans(map, definitions, "deep-night"), []);
  assert.deepEqual(
    buildWindowLightPlans(map, definitions, "morning", "heavy-rain"),
    [],
  );
  const { map: blocked } = sample();
  blocked.tiles[2 * blocked.width + 2] = "wall";
  assert.equal(
    windowFloorVisible(blocked, { x: 1, y: 2 }, { x: 3, y: 2 }),
    false,
  );
  assert.ok(
    outdoorCellIndexes(map).every(
      (index) => map.tiles[index] !== "wood" && map.tiles[index] !== "wall",
    ),
  );
  assert.equal(WEATHER_FRAMES, 6);
  assert.ok(WEATHER_FRAME_MS >= 1500);
});

test("instance action overrides drive the same menu, planner, hit cells, animation and layering without changing siblings", () => {
  const { document, map, chair, definition, actor } = sample();
  const clip = {
    frames: ["asset:actual-frame"],
    frameMs: 700,
    playback: "loop" as const,
  };
  const custom = {
    ...definition.actions[0]!,
    id: "instance:rest",
    label: "Personal rest",
    furnitureInFront: true,
    animation: clip,
  };
  chair.actions = [custom];
  const sibling: Furniture = { ...chair, id: "seat-2", x: 4, actions: null };
  map.furniture.push(sibling);
  const effective = definitionFor(document, chair)!;
  assert.deepEqual(effective.actions, [custom]);
  assert.equal(definitionFor(document, sibling), definition);
  assert.equal(furnitureStaticVisual(effective).image, clip.frames[0]);
  const route = (
    _document: SceneDocument,
    _map: RoomMap,
    _start: { x: number; y: number },
    end: { x: number; y: number },
  ) => [end];
  const plan = planFurnitureUse(
    document,
    map,
    [actor],
    actor.id,
    chair,
    custom,
    undefined,
    () => 0,
    undefined,
    route,
  );
  assert.equal(plan.usingActionId, custom.id);
  assert.equal(plan.usePointId, "seat");
  const seated: Actor = {
    ...actor,
    ...plan,
    direction: plan.direction ?? actor.direction,
    action: "sit",
  };
  const definitions = new Map([[definition.id, definition]]);
  assert.equal(
    actorArtDepth(seated, map, definitions),
    furnitureDepth(map, chair, effective) - 1,
  );
  assert.throws(
    () =>
      planFurnitureUse(
        document,
        map,
        [actor],
        actor.id,
        chair,
        definition.actions[0]!,
        undefined,
        () => 0,
        undefined,
        route,
      ),
    /动作已不存在/,
  );
  const sameIdOverride = {
    ...custom,
    id: definition.actions[0]!.id,
    characterDirection: "left" as const,
  };
  chair.actions = [sameIdOverride];
  assert.equal(
    planFurnitureUse(
      document,
      map,
      [actor],
      actor.id,
      chair,
      definition.actions[0]!,
      undefined,
      () => 0,
      undefined,
      route,
    ).direction,
    "left",
  );
  chair.actions = [];
  assert.deepEqual(definitionFor(document, chair)!.actions, []);
  assert.equal(
    furnitureAt(document, map, { x: chair.x, y: chair.y }),
    undefined,
  );
  assert.equal(
    furnitureAt(document, map, { x: sibling.x, y: sibling.y }),
    sibling,
  );
  assert.deepEqual(
    definition.actions.map((action) => action.id),
    ["sit"],
  );
});

test("camera zoom does not enlarge label or speech layout dimensions", () => {
  const normal = speechBoxSize("A viewer-authorized message", "Working", 2);
  const close = speechBoxSize("A viewer-authorized message", "Working", 3.2);
  assert.equal(normal.width * 2, close.width * 3.2);
  assert.equal(normal.height * 2, close.height * 3.2);
  assert.ok(close.width * 3.2 <= 160);
});

test("vertically adjacent padded characters keep bubbles near the visible speaker, not the transparent canvas", () => {
  const sprite = {
    width: 128,
    height: 128,
    visibleBounds: { x: 44, y: 40, width: 40, height: 84 },
  };
  const back = projectSpriteBody({ x: 100, y: 80 }, 64, sprite);
  const front = projectSpriteBody({ x: 100, y: 112 }, 64, sprite);
  assert.deepEqual(front, { x: 122, y: 132, width: 20, height: 42 });
  const scale = 3.2;
  const layouts = layoutSpeechBubbles(
    [
      { id: "back", body: back, status: "Working" },
      { id: "front", body: front, status: "Resting" },
    ],
    1024,
    896,
    scale,
  );
  const bubble = layouts.get("front")!;
  const center = front.x + front.width / 2;
  assert.ok(Math.abs(bubble.x + bubble.width / 2 - center) * scale <= 36);
  assert.equal((front.y - bubble.y - bubble.height) * scale, 6);
  assert.ok(
    bubble.y > 112,
    "bubble belongs near the visible head, not above the padded canvas",
  );
  assert.deepEqual(
    projectSpriteBody({ x: 0, y: 0 }, 64, { width: 128, height: 64 }),
    { x: 0, y: 32, width: 64, height: 32 },
    "non-square and nonhuman figures use their actual contain fit",
  );
});
