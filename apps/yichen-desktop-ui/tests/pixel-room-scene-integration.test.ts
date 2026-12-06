import assert from "node:assert/strict";
import test from "node:test";
import { projectBeichenActivitySnapshot } from "../src/modules/pixel-room/passive-activity.js";
import { getCharacterLibrary } from "../src/modules/pixel-room/scene/characters.js";
import {
  actorTriggersAutoOcclusion,
  actorUsesFurniture,
} from "../src/modules/pixel-room/scene/furniture-depth.js";
import { furnitureStaticVisual } from "../src/modules/pixel-room/scene/furniture-visual.js";
import { createRoomPreset } from "../src/modules/pixel-room/scene/preset.js";
import { planFurnitureUse } from "../src/modules/pixel-room/scene/runtime.js";
import type { Actor } from "../src/modules/pixel-room/scene/types.js";
import { actionUsePoints } from "../src/modules/pixel-room/scene/use-points.js";
import {
  gridToPoint,
  pointToGrid,
  sceneDefinition,
  sceneImage,
  scenePresetWorld,
  worldAvatar,
  worldDefinition,
  worldImage,
  worldToScene,
} from "../src/modules/pixel-room/scene-world.js";
import {
  collectAssetRefs,
  createDefaultWorld,
  findPath,
  furnitureUsePointPosition,
  validateWorld,
  type World,
} from "../src/modules/pixel-room/world-model.js";

const preset = createRoomPreset("owner-a");
const world = scenePresetWorld(preset, "owner-a", false);

test("formal preset is publishable, contains no demo identity, and keeps all maps owned by A", () => {
  assert.deepEqual(validateWorld(world, { forPublish: true }).issues, []);
  assert.equal(world.maps.length, 4);
  assert.equal(world.furnitureDefinitions.length, 28);
  assert.deepEqual(
    world.avatars.map((avatar) => avatar.id),
    ["owner", "beichen"],
  );
  assert.ok(
    world.maps.every(
      (map) =>
        map.ownership.kind === "personal" &&
        map.ownership.ownerId === "owner-a",
    ),
  );
  assert.ok(
    world.maps
      .filter((map) => map.id.endsWith("-room"))
      .every((map) => map.portals.length === 0),
  );
  assert.ok(
    world.maps
      .flatMap((map) => map.portals)
      .every(
        (portal) =>
          portal.targetMapId === "home" || portal.targetMapId === "yard",
      ),
  );
  assert.ok(
    world.maps.every((map) =>
      map.furniture.every((item) => item.content.length === 0),
    ),
  );
});

test("all direction images, frames, light cells and point anchors round trip through native World", () => {
  for (const original of preset.definitions) {
    const value = worldDefinition(original);
    const view = sceneDefinition(value);
    assert.equal(view.width, original.width);
    assert.equal(view.height, original.height);
    assert.deepEqual(view.usePoints, original.usePoints ?? []);
    assert.deepEqual(view.cellRules, original.cellRules);
    for (const direction of ["down", "left", "up", "right"] as const) {
      assert.equal(
        view.directionImages?.[direction],
        original.directionImages?.[direction],
      );
      assert.equal(
        furnitureStaticVisual(view, direction).image,
        furnitureStaticVisual(original, direction).image,
      );
    }
    for (const action of original.actions) {
      const restored = view.actions.find((item) => item.id === action.id)!;
      assert.deepEqual(restored.animation?.frames, action.animation?.frames);
      assert.deepEqual(
        restored.animation?.directions,
        action.animation?.directions,
      );
      assert.equal(restored.furnitureInFront, action.furnitureInFront ?? false);
    }
  }
});

test("all furniture use points resolve to the same integer occupancy in server and renderer", () => {
  const scene = worldToScene(world, "home");
  let checked = 0;
  for (const map of scene.maps) {
    const source = world.maps.find((item) => item.id === map.id)!;
    for (const item of map.furniture) {
      const definition = scene.definitions.find(
        (definition) => definition.id === item.definitionId,
      )!;
      for (const action of definition.actions.filter(
        (action) => actionUsePoints(definition, action).length > 0,
      )) {
        for (const point of actionUsePoints(definition, action)) {
          const user: Actor = {
            id: "owner",
            mapId: map.id,
            position: gridToPoint(source.entry),
            direction: "down",
            status: "",
          };
          const route = (
            _doc: unknown,
            _map: unknown,
            from: { x: number; y: number },
            to: { x: number; y: number },
          ) =>
            findPath(world, map.id, pointToGrid(from), pointToGrid(to))
              ?.slice(1)
              .map(gridToPoint) ?? null;
          let planned: ReturnType<typeof planFurnitureUse>;
          try {
            planned = planFurnitureUse(
              scene,
              map,
              [user],
              user.id,
              item,
              action,
              undefined,
              () => 0,
              { seatId: item.id, usePointId: point.id },
              route,
            );
            checked++;
          } catch (error) {
            assert.fail(`${item.id}/${action.id}: ${String(error)}`);
          }
          if (
            planned.usePointId &&
            planned.seatId === item.id &&
            definition.layer !== "wall"
          ) {
            assert.deepEqual(
              pointToGrid(planned.position),
              furnitureUsePointPosition(
                world,
                source.furniture.find((source) => source.id === item.id)!,
                planned.usePointId,
              ),
            );
          }
        }
      }
    }
  }
  assert.ok(checked >= 20, `only checked ${checked} action points`);
});

test("point ownership never changes another furniture's depth or transparency", () => {
  const user: Actor = {
    id: "owner",
    mapId: "home",
    position: { x: 2, y: 2 },
    direction: "left",
    status: "工作中",
    seatId: "chair",
    usePointId: "seat",
    usingFurnitureId: "desk",
    usingActionId: "work",
    action: "work-seated",
  };
  assert.equal(actorTriggersAutoOcclusion(user), false);
  assert.equal(actorUsesFurniture(user, "chair"), true);
  assert.equal(actorUsesFurniture(user, "desk"), false);
});

test("image storage never saves browser URLs; asset references remain retainable", () => {
  assert.throws(() => worldImage("blob:http://localhost/example"));
  assert.throws(() => worldImage("https://external.example/image.png"));
  const image = worldImage("asset:pra_00000000000000000000000000000001");
  assert.equal(sceneImage(image), "asset:pra_00000000000000000000000000000001");
  const next: World = { ...world, avatars: [{ ...world.avatars[0]!, image }] };
  assert.equal(
    collectAssetRefs(next).has("pra_00000000000000000000000000000001"),
    true,
  );
});

test("new default and all eight whole characters use the same integration path", () => {
  assert.equal(createDefaultWorld("owner-b").ownerId, "owner-b");
  const characters = getCharacterLibrary({});
  assert.equal(characters.length, 8);
  for (const character of characters) {
    const avatar = worldAvatar(
      {
        id: "owner",
        name: "我",
        sprite: "owner",
        accent: "#567890",
        characterId: character.id,
      },
      "owner-a",
      characters,
    );
    assert.ok(
      avatar.image.kind === "atlas" &&
        avatar.image.url.startsWith("/pixel-room/v3/"),
    );
    assert.ok(avatar.characterAnimations?.sit);
    assert.ok(avatar.characterAnimations?.["work-seated"]);
  }
});

test("passive Beichen projection uses host phases and keeps QQ content absent", () => {
  const state = {
    owner_id: "owner",
    workspace_id: "personal",
    stream_id: "worker",
    revision: 1,
    updated_at_unix_ms: 123,
    channels: [{ channel: "native", phase: "tool" }],
  } as const;
  const result = projectBeichenActivitySnapshot(
    { ...state, channels: [...state.channels] },
    true,
  );
  assert.equal(result.beichen?.state, "working");
  assert.equal(result.beichen?.statusText, "使用工具中");
  assert.equal(JSON.stringify(result).includes("private"), false);
  assert.equal(JSON.stringify(result).includes("secret"), false);
  assert.equal(
    projectBeichenActivitySnapshot({ ...state, channels: [] }).beichen?.state,
    "idle",
  );
  const qq = projectBeichenActivitySnapshot({
    ...state,
    channels: [{ channel: "qq", phase: "thinking" }],
  });
  assert.equal(qq.beichen?.statusText, "正在聊 QQ");
});
