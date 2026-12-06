import assert from "node:assert/strict";
import test from "node:test";
import {
  getCharacterLibrary,
  resolveAvatarCharacter,
} from "../src/modules/pixel-room/scene/characters.js";
import { definitionFor } from "../src/modules/pixel-room/scene/model.js";
import {
  applySceneMap,
  sceneAvatar,
  sceneCharacter,
  sceneDefinition,
  sceneImage,
  worldAvatar,
  worldCharacter,
  worldDefinition,
  worldImage,
  worldImageLookup,
  worldToScene,
} from "../src/modules/pixel-room/scene-world.js";
import {
  type Animation,
  type Avatar,
  type CharacterDefinition,
  createDefaultWorld,
  type FurnitureDefinition,
  type ImageRef,
  validateWorld,
} from "../src/modules/pixel-room/world-model.js";

function image(id: number, width: number, height: number): ImageRef {
  return {
    kind: "asset",
    assetRef: `pra_${id.toString(16).padStart(32, "0")}`,
    width,
    height,
  };
}
function fixture(): FurnitureDefinition {
  const first = image(1, 64, 96),
    second = image(2, 96, 64);
  const animation: Animation = {
    frames: [image(3, 40, 90), image(4, 40, 90)],
    frameDurationMs: 600,
    loop: false,
  };
  return {
    id: "legacy:desk",
    version: 7,
    category: "legacy",
    name: "Saved desk",
    footprint: { columns: 2, rows: 2 },
    blocking: true,
    image: first,
    anchor: { x: 0.3, y: 0.8 },
    orientationImages: { down: first, left: second },
    supportedOrientations: ["down", "left"],
    animations: {
      legacy_anim: animation,
      accent: { frames: [image(5, 100, 60)], frameDurationMs: 900, loop: true },
      unused: { frames: [image(6, 48, 72)], frameDurationMs: 1200, loop: true },
    },
    usePoints: [
      {
        id: "seat",
        approach: { column: 1, row: 2 },
        position: { column: 1, row: 0 },
        direction: "left",
        pose: "lying",
        capacity: 2,
      },
    ],
    actions: [
      {
        id: "rest",
        name: "Rest",
        usePointId: "seat",
        duration: "temporary",
        effects: [
          { kind: "state", text: "First state", pose: "sitting" },
          { kind: "content_add", contentKind: "image" },
          { kind: "animate", animationId: "legacy_anim" },
          { kind: "state", text: "Second state", pose: "lying" },
          { kind: "animate", animationId: "accent" },
        ],
      },
      {
        id: "open",
        name: "Open",
        usePointId: null,
        duration: "state",
        animationId: "accent",
        effects: [
          { kind: "state", text: "Opened", pose: "standing" },
          { kind: "shortcut", bindingId: "component:registered:old" },
          { kind: "animate", animationId: "accent" },
        ],
      },
    ],
    shadow: { enabled: true, width: 2, depth: 0.5, opacity: 0.2 },
    light: {
      enabled: true,
      kind: "lamp",
      color: "#ffeebb",
      radius: 4,
      intensity: 0.6,
      activeActionIds: ["open"],
    },
  };
}
function avatarFixture(): Avatar {
  const source = fixture();
  return {
    id: "member:actual",
    ownerId: "workspace",
    name: "Saved member",
    image: source.image,
    anchor: { x: 0.35, y: 0.85 },
    headAnchor: { x: 0.45, y: 0.2 },
    poses: {
      sitting: {
        image: image(7, 48, 64),
        animation: source.animations.legacy_anim!,
      },
    },
    directionImages: source.orientationImages,
    characterAnimations: {
      work: source.animations.legacy_anim!,
      idle: source.animations.accent!,
    },
    contactPoints: { work: { left: { x: 0.7, y: 0.8 } } },
  };
}

test("untouched legacy furniture and a name-only edit preserve every native field", () => {
  const previous = fixture(),
    snapshot = structuredClone(previous);
  const sourceWorld = createDefaultWorld("workspace");
  assert.deepEqual(
    validateWorld({
      ...sourceWorld,
      furnitureDefinitions: [...sourceWorld.furnitureDefinitions, previous],
    }).issues,
    [],
  );
  const view = sceneDefinition(previous);
  assert.deepEqual(worldDefinition(view, previous), previous);
  assert.deepEqual(
    worldDefinition({ ...view, name: "Renamed desk" }, previous),
    { ...previous, name: "Renamed desk" },
  );
  assert.deepEqual(previous, snapshot);
});

test("renaming a native action keeps durations, legacy point bindings, compound effects and animation IDs", () => {
  const previous = fixture(),
    view = sceneDefinition(previous);
  const actions = view.actions.map((action) =>
    action.id === "rest" ? { ...action, label: "New name" } : action,
  );
  const next = worldDefinition({ ...view, actions }, previous);
  assert.deepEqual(
    next.actions,
    previous.actions.map((action) =>
      action.id === "rest" ? { ...action, name: "New name" } : action,
    ),
  );
  assert.deepEqual(next.animations, previous.animations);
});

test("editing the projected status or shortcut updates only that effect", () => {
  const previous = fixture(),
    view = sceneDefinition(previous);
  const actions = view.actions.map((action) =>
    action.id === "rest"
      ? { ...action, status: "Changed first state" }
      : {
          ...action,
          module: "registered:new",
          moduleKind: "component" as const,
        },
  );
  const next = worldDefinition({ ...view, actions }, previous);
  const expected = previous.actions.map((action) => ({
    ...action,
    effects: action.effects.map((effect, index) =>
      action.id === "rest" && index === 0
        ? { ...effect, text: "Changed first state" }
        : action.id === "open" && effect.kind === "shortcut"
          ? { ...effect, bindingId: "component:registered:new" }
          : effect,
    ),
  }));
  assert.deepEqual(next.actions, expected);
  assert.deepEqual(next.animations, previous.animations);
});

test("editing a clip keeps its native key, unrelated clips and non-square frame metadata", () => {
  const previous = fixture(),
    view = sceneDefinition(previous);
  const actions = view.actions.map((action) =>
    action.id === "rest"
      ? { ...action, animation: { ...action.animation!, frameMs: 750 } }
      : action,
  );
  const next = worldDefinition({ ...view, actions }, previous);
  assert.deepEqual(
    Object.keys(next.animations),
    Object.keys(previous.animations),
  );
  assert.deepEqual(next.animations.legacy_anim, {
    ...previous.animations.legacy_anim,
    frameDurationMs: 750,
  });
  assert.deepEqual(next.animations.accent, previous.animations.accent);
  assert.deepEqual(next.animations.unused, previous.animations.unused);
  assert.deepEqual(next.actions, previous.actions);
});

test("explicit shape removal does not delete other effects or stored clips", () => {
  const previous = fixture(),
    view = sceneDefinition(previous);
  const actions = view.actions.map((action) =>
    action.id === "open" ? { ...action, animation: undefined } : action,
  );
  const next = worldDefinition({ ...view, actions }, previous);
  const old = previous.actions[1]!,
    changed = next.actions[1]!;
  assert.equal(changed.animationId, undefined);
  assert.deepEqual(
    changed.effects,
    old.effects.filter((effect) => effect.kind !== "animate"),
  );
  assert.equal(changed.duration, old.duration);
  assert.deepEqual(next.animations, previous.animations);
});

test("point label and coordinate edits retain native approach, pose, capacity and legacy geometry", () => {
  const previous = fixture(),
    view = sceneDefinition(previous),
    point = view.usePoints![0]!;
  const renamed = worldDefinition(
    { ...view, usePoints: [{ ...point, label: "New seat" }] },
    previous,
  );
  assert.deepEqual(renamed.usePoints[0], {
    ...previous.usePoints[0],
    label: "New seat",
  });
  const positions = { down: { x: 0.75, y: 0.6 }, left: { x: 0.4, y: 0.5 } };
  const moved = worldDefinition(
    { ...view, usePoints: [{ ...point, positions }] },
    previous,
  );
  assert.deepEqual(moved.usePoints[0], { ...previous.usePoints[0], positions });
  const unbound = worldDefinition(
    {
      ...view,
      actions: view.actions.map((action) =>
        action.id === "rest" ? { ...action, usePointIds: [] } : action,
      ),
    },
    previous,
  );
  assert.equal(unbound.actions[0]!.usePointId, null);
  assert.deepEqual(unbound.actions[0]!.usePointIds, []);
});

test("explicit property clears are not resurrected by previous-native preservation", () => {
  const previous = fixture(),
    view = sceneDefinition(previous);
  const next = worldDefinition(
    { ...view, light: undefined, shadow: undefined },
    previous,
  );
  assert.equal(next.light, undefined);
  assert.equal(next.shadow, undefined);
  assert.deepEqual(next.actions, previous.actions);
});

test("source lookup deduplicates persisted references and imports override older metadata", () => {
  const first = image(1, 64, 96),
    second = image(2, 80, 40);
  const lookup = worldImageLookup({
    image: first,
    repeated: [{ ...first }, second],
  });
  assert.equal(lookup.size, 2);
  assert.equal(worldImage(sceneImage(first), lookup), first);
  const replacement = image(1, 100, 120);
  const combined = worldImageLookup(
    { image: first },
    new Map([[sceneImage(first), replacement]]),
  );
  assert.equal(worldImage(sceneImage(first), combined), replacement);
});

test("avatar rename and a single contact edit preserve poses, anchors and all image dimensions", () => {
  const previous = avatarFixture(),
    view = sceneAvatar(previous);
  const renamed = worldAvatar(
    { ...view, name: "Renamed member" },
    previous.ownerId,
    [],
    undefined,
    previous,
  );
  assert.deepEqual(renamed, { ...previous, name: "Renamed member" });
  const contactPoints = {
    ...view.contactPoints,
    work: { left: { x: 0.65, y: 0.8 } },
  };
  const changed = worldAvatar(
    { ...view, contactPoints },
    previous.ownerId,
    [],
    undefined,
    previous,
  );
  assert.deepEqual(changed, { ...previous, contactPoints });
});

test("materializing a referenced library appearance cannot overwrite native avatar graphics during a rename", () => {
  const characters = getCharacterLibrary({});
  const previous: Avatar = {
    ...avatarFixture(),
    characterId: characters[0]!.id,
  };
  const materialized = resolveAvatarCharacter(
    sceneAvatar(previous),
    characters,
  );
  const next = worldAvatar(
    { ...materialized, name: "Renamed member" },
    previous.ownerId,
    characters,
    undefined,
    previous,
  );
  assert.deepEqual(next, { ...previous, name: "Renamed member" });
});

test("character definition edits preserve persisted frame metadata and use canvas size for newly adopted frames", () => {
  const avatar = avatarFixture();
  const previous: CharacterDefinition = {
    id: "custom:legacy",
    ownerId: avatar.ownerId,
    name: "Character",
    image: avatar.image,
    directionImages: avatar.directionImages!,
    characterAnimations: avatar.characterAnimations!,
    contactPoints: avatar.contactPoints!,
  };
  const view = sceneCharacter(previous);
  assert.deepEqual(
    worldCharacter(
      { ...view, name: "Renamed character" },
      previous.ownerId,
      undefined,
      previous,
    ),
    { ...previous, name: "Renamed character" },
  );
  const adopted = worldCharacter(
    {
      id: "custom:new",
      name: "New character",
      image: sceneImage(image(20, 64, 96)),
      canvasSize: { width: 64, height: 96 },
      animations: {
        idle: {
          frames: [sceneImage(image(21, 64, 96))],
          frameMs: 1000,
          playback: "loop",
        },
      },
    },
    avatar.ownerId,
  );
  assert.deepEqual(adopted.image, image(20, 64, 96));
  assert.deepEqual(
    adopted.characterAnimations!.idle!.frames[0],
    image(21, 64, 96),
  );
});

test("unrelated map edits preserve native instance actions and all retained content", () => {
  const source = createDefaultWorld("workspace"),
    map = source.maps[0]!,
    old = map.furniture[0]!;
  const content = [
    {
      id: "content:one",
      authorId: "member:actual",
      authorName: "Real member",
      createdAt: "2026-10-02T00:00:00.000Z",
      content: { kind: "text" as const, text: "Retained native content" },
    },
  ];
  const actions = [
    {
      id: "instance-action",
      name: "Custom instance",
      duration: "temporary" as const,
      usePointId: null,
      effects: [
        {
          kind: "state" as const,
          text: "Custom state",
          pose: "standing" as const,
        },
        { kind: "content_view" as const },
      ],
    },
  ];
  const instance = {
    ...old,
    actions,
    content,
    currentContentId: content[0]!.id,
    switchedBy: { memberId: "member:actual", displayName: "Real member" },
    blockingOverride: false,
  };
  const world = {
    ...source,
    maps: source.maps.map((item) =>
      item.id === map.id
        ? { ...item, furniture: [instance, ...map.furniture.slice(1)] }
        : item,
    ),
  };
  assert.deepEqual(validateWorld(world).issues, []);
  const scene = worldToScene(world, map.id);
  const projected = scene.maps[0]!.furniture[0]!;
  assert.deepEqual(
    projected.actions!.map((action) => action.id),
    ["instance-action"],
  );
  assert.equal(
    definitionFor(scene, projected)!.actions[0]!.status,
    "Custom state",
  );
  const next = applySceneMap(world, { ...scene.maps[0]!, name: "Renamed map" });
  assert.deepEqual(next.maps[0]!.furniture[0], instance);
  assert.deepEqual(next.maps[0]!.tiles, map.tiles);
});

test("map projection preserves explicit portal pairing and allows deliberate unlinking", () => {
  const source = createDefaultWorld("workspace");
  const world = {
    ...source,
    maps: source.maps.map((map) => ({
      ...map,
      portals: map.portals.map((portal) => ({
        ...portal,
        pairedPortalId: source.maps.find(
          (target) => target.id === portal.targetMapId,
        )!.portals[0]!.id,
      })),
    })),
  };
  const view = worldToScene(world, world.maps[0]!.id).maps[0]!;
  assert.equal(
    view.portals[0]!.pairedPortalId,
    world.maps[0]!.portals[0]!.pairedPortalId,
  );
  assert.deepEqual(
    applySceneMap(world, { ...view, name: "Renamed map" }).maps[0]!.portals,
    world.maps[0]!.portals,
  );
  const { pairedPortalId: _paired, ...single } = view.portals[0]!;
  const unpaired = applySceneMap(world, { ...view, portals: [single] });
  assert.equal(unpaired.maps[0]!.portals[0]!.pairedPortalId, undefined);
});
