import assert from "node:assert/strict";
import test from "node:test";
import { createTestWorld as createDefaultWorld } from "./world-test-fixtures.js";
import {
  addContentEntry,
  applyMapEdit,
  avatarImageForPose,
  type ContentEntry,
  canEditMap,
  canUsePoint,
  collectAssetRefs,
  connectedFurnitureUseCells,
  createFurnitureInstance,
  createDefaultWorld as createPresetWorld,
  findPath,
  furnitureCellRules,
  furnitureDefinitionFor,
  furnitureFootprint,
  furnitureUsePointApproach,
  furnitureUsePointPosition,
  type GridPoint,
  type ImageRef,
  isWalkable,
  normalizeContentUrl,
  parseWorld,
  portalAt,
  type RoomMap,
  removeContentEntry,
  safePortalDestination,
  switchCurrentContent,
  validateWorld,
  validContent,
  type World,
} from "./world-model.js";

const owner = { memberId: "owner-a", role: "owner" } as const;
const visitor = { memberId: "member-b", role: "member" } as const;
const asset = (assetRef: string): ImageRef => ({
  kind: "asset",
  assetRef,
  width: 24,
  height: 24,
});
const withHome = (world: World, update: (map: RoomMap) => RoomMap): World => ({
  ...world,
  maps: world.maps.map((map) => (map.id === "home" ? update(map) : map)),
});

test("minimal static geometry is publishable and contains two safe reciprocal doors", () => {
  const world = createDefaultWorld(owner.memberId);
  assert.deepEqual(validateWorld(world, { forPublish: true }), {
    valid: true,
    issues: [],
  });
  assert.equal(world.maps.length, 2);
  for (const map of world.maps) {
    const destination = safePortalDestination(world, map.portals[0]!);
    assert.ok(destination);
    assert.ok(isWalkable(world, destination.mapId, destination.position));
    assert.equal(
      portalAt(
        world.maps.find((entry) => entry.id === destination.mapId)!,
        destination.position,
      ),
      null,
    );
  }
  assert.ok(
    world.furnitureDefinitions.every(
      (definition) => Object.keys(definition.animations).length === 0,
    ),
  );
});

test("four-direction BFS returns each step and never crosses furniture or walls", () => {
  const world = createDefaultWorld(owner.memberId);
  const start = world.maps[0]!.entry;
  const end = { column: 4, row: 6 };
  const path = findPath(world, "home", start, end);
  assert.ok(path);
  assert.deepEqual(path[0], start);
  assert.deepEqual(path.at(-1), end);
  for (const [index, point] of path.entries()) {
    assert.ok(isWalkable(world, "home", point));
    const previous: GridPoint | undefined = path[index - 1];
    if (previous !== undefined)
      assert.equal(
        Math.abs(point.column - previous.column) +
          Math.abs(point.row - previous.row),
        1,
      );
  }
  assert.equal(findPath(world, "home", start, { column: 3, row: 3 }), null);
  assert.equal(findPath(world, "home", start, { column: 0, row: 0 }), null);
  assert.equal(findPath(world, "missing", start, end), null);
});

test("portals on destination trigger tiles choose a connected safe neighbor", () => {
  const world = createDefaultWorld(owner.memberId);
  const portal = {
    ...world.maps[0]!.portals[0]!,
    targetPosition: world.maps[1]!.portals[0]!.position,
  };
  const destination = safePortalDestination(world, portal);
  assert.ok(destination);
  assert.notDeepEqual(destination.position, portal.targetPosition);
  const missing = { ...portal, targetMapId: "missing" };
  assert.equal(safePortalDestination(world, missing), null);
  assert.equal(
    safePortalDestination(world, {
      ...portal,
      targetPosition: { column: 0, row: 0 },
    }),
    null,
  );
});

test("published spaces may have no portals or only a one-way portal", () => {
  const base = createDefaultWorld(owner.memberId);
  const world = {
    ...base,
    maps: base.maps.map((map) => ({ ...map, portals: [] })),
  };
  assert.equal(validateWorld(world).valid, true);
  assert.equal(validateWorld(world, { forPublish: true }).valid, true);
  const oneWay = withHome(world, (map) => ({
    ...map,
    portals: [
      { ...base.maps[0]!.portals[0]!, pairedPortalId: "future-return" },
    ],
  }));
  assert.equal(validateWorld(oneWay, { forPublish: true }).valid, true);
  assert.equal(
    validateWorld(
      withHome(oneWay, (map) => ({
        ...map,
        portals: [{ ...map.portals[0]!, pairedPortalId: "invalid id" }],
      })),
    ).valid,
    false,
  );
});

test("one standable entry is enough but blocked entry remains an unfinished draft", () => {
  const base = createDefaultWorld(owner.memberId);
  const world = {
    ...base,
    maps: base.maps.map((map) => ({
      ...map,
      furniture: [],
      portals: [],
      tiles: map.tiles.map((tile, index) => ({
        ...tile,
        walkableOverride:
          index === map.entry.row * map.columns + map.entry.column,
      })),
    })),
  };
  assert.equal(validateWorld(world, { forPublish: true }).valid, true);
  const blocked = withHome(world, (map) => ({
    ...map,
    tiles: map.tiles.map((tile) => ({ ...tile, walkableOverride: false })),
  }));
  assert.equal(validateWorld(blocked).valid, true);
  assert.ok(
    validateWorld(blocked, { forPublish: true }).issues.some(
      (issue) => issue.code === "blocked_entry",
    ),
  );
});

test("publication rejects missing target, blocked entry, and unreachable use point", () => {
  const base = createDefaultWorld(owner.memberId);
  const world = withHome(base, (map) => ({
    ...map,
    entry: { column: 0, row: 0 },
    portals: [{ ...map.portals[0]!, targetMapId: "missing" }],
  }));
  const result = validateWorld(world, { forPublish: true });
  assert.ok(result.issues.some((issue) => issue.code === "blocked_entry"));
  assert.ok(
    result.issues.some((issue) => issue.code === "invalid_portal_target"),
  );
  assert.ok(
    result.issues.some((issue) => issue.code === "unreachable_use_point"),
  );
});

test("personal and public map editing use ownership, not room visitation", () => {
  const base = createDefaultWorld(owner.memberId);
  const personal = base.maps[0]!;
  const publicMap: RoomMap = { ...personal, ownership: { kind: "public" } };
  assert.equal(canEditMap(personal, owner), true);
  assert.equal(canEditMap(personal, { ...visitor, role: "admin" }), false);
  assert.equal(canEditMap(publicMap, visitor), true);
  assert.equal(canEditMap(publicMap, { ...visitor, role: "admin" }), true);
  assert.ok(isWalkable(base, personal.id, personal.entry));
  assert.deepEqual(
    findPath(base, personal.id, personal.entry, personal.entry),
    [personal.entry],
  );
  assert.throws(
    () =>
      applyMapEdit(base, "home", visitor, (map) => ({
        ...map,
        name: "changed",
      })),
    /map_edit_denied/,
  );
  assert.throws(
    () =>
      applyMapEdit(base, "home", owner, (map) => ({
        ...map,
        ownership: { kind: "public" },
      })),
    /map_identity_changed/,
  );
});

test("blocking footprints cannot overlap, but nonblocking decoration may share cells", () => {
  const base = createDefaultWorld(owner.memberId);
  const overlapping = createFurnitureInstance("overlap", "bookcase", {
    column: 3,
    row: 3,
  });
  assert.ok(
    validateWorld(
      withHome(base, (map) => ({
        ...map,
        furniture: [...map.furniture, overlapping],
      })),
    ).issues.some((issue) => issue.code === "blocking_overlap"),
  );
  const decoration = { ...overlapping, blockingOverride: false };
  assert.equal(
    validateWorld(
      withHome(base, (map) => ({
        ...map,
        furniture: [...map.furniture, decoration],
      })),
    ).valid,
    true,
  );
});

test("zero to ten frames are legal, mismatched or excess frames and fast animation are rejected", () => {
  const base = createDefaultWorld(owner.memberId);
  const withFrames = (
    frames: ReadonlyArray<ImageRef>,
    frameDurationMs = 1000,
  ): World => ({
    ...base,
    furnitureDefinitions: base.furnitureDefinitions.map((definition, index) =>
      index === 0
        ? {
            ...definition,
            animations: { test: { frames, frameDurationMs, loop: true } },
          }
        : definition,
    ),
  });
  assert.equal(validateWorld(withFrames([])).valid, true);
  assert.equal(
    validateWorld(withFrames(Array.from({ length: 10 }, () => asset("frame"))))
      .valid,
    true,
  );
  assert.equal(
    validateWorld(withFrames(Array.from({ length: 11 }, () => asset("frame"))))
      .valid,
    false,
  );
  assert.equal(
    validateWorld(
      withFrames([asset("first"), { ...asset("second"), height: 48 }]),
    ).valid,
    false,
  );
  assert.equal(validateWorld(withFrames([asset("first")], 16)).valid, false);
});

test("missing actor poses and zero-frame animation retain the actor's own base image", () => {
  const avatar = createDefaultWorld(owner.memberId).avatars[0]!;
  assert.equal(avatarImageForPose(avatar, "lying"), avatar.image);
  assert.equal(
    avatarImageForPose(
      {
        ...avatar,
        poses: {
          sitting: {
            image: null,
            animation: { frames: [], frameDurationMs: 1000, loop: true },
          },
        },
      },
      "sitting",
    ),
    avatar.image,
  );
  const frames = [asset("first"), asset("second")];
  const animated = {
    ...avatar,
    poses: {
      standing: {
        image: null,
        animation: { frames, frameDurationMs: 1000, loop: true },
      },
    },
  };
  assert.equal(avatarImageForPose(animated, "standing", 1), frames[1]);
  assert.equal(avatarImageForPose(animated, "standing", 1, true), avatar.image);
});

test("furniture point capacity excludes the caller and does not treat passers-by as occupants", () => {
  const world = createDefaultWorld(owner.memberId);
  const definition = furnitureDefinitionFor(
    world,
    world.maps[0]!.furniture[0]!,
  )!;
  assert.equal(
    canUsePoint(definition, "bookshelf", "front", owner.memberId, []),
    true,
  );
  assert.equal(
    canUsePoint(definition, "bookshelf", "front", owner.memberId, [
      {
        memberId: visitor.memberId,
        furnitureId: "bookshelf",
        usePointId: "front",
      },
    ]),
    false,
  );
  assert.equal(
    canUsePoint(definition, "bookshelf", "front", owner.memberId, [
      {
        memberId: owner.memberId,
        furnitureId: "bookshelf",
        usePointId: "front",
      },
    ]),
    true,
  );
});

test("content list and current item are independent, any member can switch and switching names its member", () => {
  const base = createDefaultWorld(owner.memberId);
  const entry: ContentEntry = {
    id: "note-1",
    authorId: visitor.memberId,
    authorName: "成员 B",
    createdAt: "2026-10-01T00:00:00.000Z",
    content: { kind: "text", text: "共同的笔记" },
  };
  const added = addContentEntry(base, "home", "bookshelf", entry, visitor);
  assert.equal(added.maps[0]!.furniture[0]!.currentContentId, null);
  const switched = switchCurrentContent(added, "home", "bookshelf", entry.id, {
    ...owner,
    displayName: "我",
  });
  assert.deepEqual(switched.maps[0]!.furniture[0]!.switchedBy, {
    memberId: owner.memberId,
    displayName: "我",
  });
  assert.equal(
    switchCurrentContent(switched, "home", "bookshelf", entry.id, {
      ...visitor,
      displayName: "成员 B",
    }),
    switched,
  );
  assert.throws(
    () =>
      removeContentEntry(switched, "home", "bookshelf", entry.id, {
        memberId: "stranger",
        role: "member",
      }),
    /content_edit_denied/,
  );
  const deleted = removeContentEntry(
    switched,
    "home",
    "bookshelf",
    entry.id,
    owner,
  );
  assert.equal(deleted.maps[0]!.furniture[0]!.currentContentId, null);
  assert.equal(deleted.maps[0]!.furniture[0]!.content.length, 0);
  assert.throws(
    () =>
      switchCurrentContent(deleted, "home", "bookshelf", entry.id, {
        ...owner,
        displayName: "我",
      }),
    /content_not_found/,
  );
});

test("new content validates author and 4096 Unicode characters", () => {
  assert.equal(validContent({ kind: "text", text: "文".repeat(4_096) }), true);
  assert.equal(validContent({ kind: "text", text: "文".repeat(4_097) }), false);
  const world = createDefaultWorld(owner.memberId);
  const entry: ContentEntry = {
    id: "note",
    authorId: visitor.memberId,
    authorName: "B",
    createdAt: "2026-10-01T00:00:00.000Z",
    content: { kind: "text", text: "one" },
  };
  assert.throws(
    () => addContentEntry(world, "home", "bookshelf", entry, owner),
    /content_author_mismatch/,
  );
});

test("asset reference collection covers static, optional frames, unused versions, avatar poses and all content", () => {
  const base = createDefaultWorld(owner.memberId);
  const firstDefinition = base.furnitureDefinitions[0]!;
  const world: World = {
    ...base,
    tileDefinitions: [
      {
        ...base.tileDefinitions[0]!,
        image: asset("tile"),
        animations: {
          slow: {
            frames: [asset("tile-frame")],
            frameDurationMs: 1000,
            loop: true,
          },
        },
      },
      ...base.tileDefinitions.slice(1),
    ],
    furnitureDefinitions: [
      {
        ...firstDefinition,
        image: asset("furniture"),
        orientationImages: { down: asset("direction") },
        animations: {
          slow: {
            frames: [asset("furniture-frame")],
            frameDurationMs: 1000,
            loop: true,
          },
        },
      },
      ...base.furnitureDefinitions.slice(1),
      { ...firstDefinition, version: 2, image: asset("unused-version") },
    ],
    avatars: [
      {
        ...base.avatars[0]!,
        image: asset("person"),
        poses: {
          sitting: {
            image: asset("person-pose"),
            animation: {
              frames: [asset("person-frame")],
              frameDurationMs: 1000,
              loop: true,
            },
          },
        },
      },
      base.avatars[1]!,
    ],
  };
  const withContent = addContentEntry(
    world,
    "home",
    "bookshelf",
    {
      id: "image-1",
      authorId: owner.memberId,
      authorName: "我",
      createdAt: "2026-10-01T00:00:00.000Z",
      content: {
        kind: "image",
        assetRef: "content",
        mimeType: "image/png",
        displayName: "图",
      },
    },
    owner,
  );
  assert.deepEqual(
    [...collectAssetRefs(withContent)].sort(),
    [
      "content",
      "direction",
      "furniture",
      "furniture-frame",
      "person",
      "person-frame",
      "person-pose",
      "tile",
      "tile-frame",
      "unused-version",
    ].sort(),
  );
});

test("unsafe URLs and executable image references never enter the runtime model", () => {
  assert.equal(normalizeContentUrl("javascript:alert(1)"), null);
  assert.equal(normalizeContentUrl("file:///C:/secret"), null);
  assert.equal(normalizeContentUrl("https://user:pass@example.com"), null);
  assert.equal(
    normalizeContentUrl("https://example.com"),
    "https://example.com/",
  );
  const world = createDefaultWorld(owner.memberId);
  assert.throws(
    () =>
      parseWorld({
        ...world,
        avatars: [
          {
            ...world.avatars[0]!,
            image: {
              ...world.avatars[0]!.image,
              url: "https://external/script.svg",
            },
          },
        ],
      }),
    /invalid_world/,
  );
  assert.throws(
    () => parseWorld({ ...world, schemaVersion: 4 }),
    /unsupported_version/,
  );
});

test("unknown effects cannot execute and animation actions must refer to defined groups", () => {
  const base = createDefaultWorld(owner.memberId);
  const changed = (effects: unknown[]): unknown => ({
    ...base,
    furnitureDefinitions: base.furnitureDefinitions.map((definition, index) =>
      index === 0
        ? {
            ...definition,
            actions: [
              {
                id: "danger",
                name: "test",
                duration: "state",
                usePointId: null,
                effects,
              },
            ],
          }
        : definition,
    ),
  });
  assert.throws(
    () => parseWorld(changed([{ kind: "run_script", script: "bad" }])),
    /unknown_or_invalid_effect/,
  );
  assert.throws(
    () => parseWorld(changed([{ kind: "animate", animationId: "missing" }])),
    /missing_animation/,
  );
});

test("fresh presets share the native template while rebinding every personal owner", () => {
  const first = createPresetWorld(owner.memberId);
  const second = createPresetWorld(visitor.memberId);
  assert.equal(validateWorld(first, { forPublish: true }).valid, true);
  assert.ok(first.maps.every((map) => isWalkable(first, map.id, map.entry)));
  assert.ok(
    first.maps
      .filter((map) => map.id === "home" || map.id === "yard")
      .every((map) =>
        map.portals.every(
          (portal) =>
            portal.targetMapId === "home" || portal.targetMapId === "yard",
        ),
      ),
  );
  assert.ok(
    first.maps
      .filter((map) => map.id === "owner-room" || map.id === "neighbor-room")
      .every((map) => map.portals.length === 0),
  );
  assert.equal(first.ownerId, owner.memberId);
  assert.ok(
    first.maps.every(
      (map) =>
        map.ownership.kind === "personal" &&
        map.ownership.ownerId === owner.memberId,
    ),
  );
  assert.ok(first.avatars.every((avatar) => avatar.ownerId === owner.memberId));
  assert.ok(
    (first.characterDefinitions ?? []).every(
      (character) => character.ownerId === owner.memberId,
    ),
  );
  assert.equal(second.ownerId, visitor.memberId);
  assert.notEqual(first.maps[0], second.maps[0]);
});

test("directional animations, personal character libraries, lighting and finite official presets round trip", () => {
  const base = createDefaultWorld(owner.memberId);
  const image: ImageRef = {
    kind: "atlas",
    url: "/pixel-room/v3/furniture.png",
    columns: 1,
    rows: 1,
    column: 0,
    row: 0,
    width: 24,
    height: 24,
    preset: "art:furniture:chair:left",
  };
  const definition = base.furnitureDefinitions[0]!;
  const world: World = {
    ...base,
    furnitureDefinitions: [
      {
        ...definition,
        image,
        renderHeight: definition.footprint.rows + 2,
        layer: "object",
        capacity: 4,
        cellRules: [{ x: 0, y: 0, blocked: true, interactive: true }],
        shadow: { enabled: true, width: 2.25, depth: 1.5, opacity: 0.4 },
        light: {
          enabled: true,
          kind: "lamp",
          cell: { x: 0, y: 0 },
          color: "#F1DA87",
          radius: 4.5,
          intensity: 0.8,
          activeActionIds: ["switch"],
        },
        defaultAnimationActionId: "switch",
        animations: {
          on: {
            frames: [],
            directions: { down: [], left: [asset("furniture-left")] },
            frameDurationMs: 500,
            loop: true,
          },
        },
        actions: [
          {
            id: "switch",
            name: "Switch",
            usePointId: "front",
            usePointIds: ["front"],
            duration: "state",
            characterAction: "work-seated",
            characterDirection: "auto",
            furnitureInFront: true,
            animationId: "on",
            effects: [{ kind: "state", text: "Working", pose: "sitting" }],
          },
        ],
        usePoints: [
          {
            ...definition.usePoints[0]!,
            label: "Seat",
            positions: { down: { x: 0.5, y: 0.75 }, left: { x: 0.4, y: 0.8 } },
          },
        ],
      },
      ...base.furnitureDefinitions.slice(1),
    ],
    avatars: [
      {
        ...base.avatars[0]!,
        characterId: "builtin.owner",
        directionImages: { left: asset("character-left") },
        characterAnimations: {
          walk: {
            frames: [],
            directions: {
              down: Array.from({ length: 10 }, () => asset("walk-down")),
              left: [{ ...asset("walk-left"), height: 48 }],
            },
            frameDurationMs: 1000,
            loop: true,
          },
        },
        contactPoints: { sit: { down: { x: 0.5, y: 0.85 } } },
      },
      base.avatars[1]!,
    ],
    characterDefinitions: [
      {
        id: "personal-character",
        ownerId: owner.memberId,
        name: "Personal",
        image: asset("library-base"),
        directionImages: { right: asset("library-right") },
        characterAnimations: {
          idle: {
            frames: [],
            directions: { up: [asset("library-idle")] },
            frameDurationMs: 2000,
            loop: true,
          },
        },
        contactPoints: { lie: { left: { x: 0.55, y: 0.6 } } },
      },
    ],
    maps: base.maps.map((map) => ({
      ...map,
      outdoor: map.id === "yard",
      wallHeight: 3,
      lighting: {
        enabled: true,
        shadows: true,
        mode: "manual",
        phase: "evening",
        weather: "light-rain",
        weatherEffects: true,
      },
    })),
  };
  assert.deepEqual(parseWorld(JSON.parse(JSON.stringify(world))), world);
  assert.deepEqual(
    [...collectAssetRefs(world)].sort(),
    [
      "furniture-left",
      "character-left",
      "walk-down",
      "walk-left",
      "library-base",
      "library-right",
      "library-idle",
    ].sort(),
  );
  const invalid = structuredClone(world) as unknown as Record<string, unknown>;
  const avatars = invalid.avatars as Array<Record<string, unknown>>;
  const animations = avatars[0]!.characterAnimations as Record<
    string,
    { directions: { down: ImageRef[] } }
  >;
  animations.walk!.directions.down.push(asset("eleventh-frame"));
  assert.throws(() => parseWorld(invalid), /invalid_direction_frames/);
  for (const preset of [
    "anim:furniture:tv:right:9",
    "art:furniture:writing_desk:down",
  ])
    assert.equal(
      parseWorld({
        ...world,
        avatars: [
          { ...world.avatars[0]!, image: { ...image, preset } },
          world.avatars[1]!,
        ],
      }).avatars[0]!.image.kind,
      "atlas",
    );
  for (const preset of [
    "anim:actor:owner:down:0",
    "anim:furniture:tv:right:10",
    "art:furniture:chair:diagonal",
    "javascript:alert(1)",
  ])
    assert.throws(
      () =>
        parseWorld({
          ...world,
          avatars: [
            { ...world.avatars[0]!, image: { ...image, preset } },
            world.avatars[1]!,
          ],
        }),
      /invalid_image_source/,
    );
});

test("rotated cell masks determine blocking and leave unspecified or floor cells passable", () => {
  const base = createDefaultWorld(owner.memberId);
  const definition = {
    ...base.furnitureDefinitions[0]!,
    footprint: { columns: 2, rows: 3 },
    renderHeight: 5,
    supportedOrientations: ["down", "left", "up", "right"] as const,
    orientationImages: {
      left: asset("left"),
      up: asset("up"),
      right: asset("right"),
    },
    cellRules: [
      { x: 0, y: 0, blocked: true, interactive: false },
      { x: 1, y: 2, blocked: false, interactive: true },
    ],
    usePoints: [],
  };
  for (const [orientation, blocked] of [
    ["down", { column: 4, row: 4 }],
    ["left", { column: 6, row: 4 }],
    ["up", { column: 5, row: 6 }],
    ["right", { column: 4, row: 5 }],
  ] as const) {
    const instance = {
      ...createFurnitureInstance("mask", definition.id, { column: 4, row: 4 }),
      orientation,
    };
    const world = withHome(
      {
        ...base,
        furnitureDefinitions: [
          definition,
          ...base.furnitureDefinitions.slice(1),
        ],
      },
      (map) => ({ ...map, furniture: [instance] }),
    );
    assert.equal(validateWorld(world).valid, true);
    assert.equal(isWalkable(world, "home", blocked), false);
    assert.deepEqual(
      furnitureCellRules(world, instance)
        .filter((cell) => cell.blocked)
        .map(({ column, row }) => ({ column, row })),
      [blocked],
    );
    assert.equal(
      furnitureCellRules(world, instance).filter((cell) => cell.interactive)
        .length,
      1,
    );
    if (orientation === "left")
      assert.deepEqual(furnitureFootprint(definition, orientation), {
        columns: 3,
        rows: 2,
        renderHeight: 4,
      });
  }
  const floor = {
    ...definition,
    layer: "floor" as const,
    cellRules: [{ x: 0, y: 0, blocked: false, interactive: true }],
  };
  const instance = createFurnitureInstance("floor", floor.id, {
    column: 4,
    row: 4,
  });
  const world = withHome(
    {
      ...base,
      furnitureDefinitions: [floor, ...base.furnitureDefinitions.slice(1)],
    },
    (map) => ({ ...map, furniture: [instance] }),
  );
  assert.equal(isWalkable(world, "home", instance.position), true);
});

test("normalized use points publish through a connected reachable edge, not a blocked headboard approach", () => {
  const base = createDefaultWorld(owner.memberId);
  const definition = {
    ...base.furnitureDefinitions[0]!,
    footprint: { columns: 2, rows: 3 },
    renderHeight: 5,
    capacity: 2,
    usePoints: [
      {
        id: "head",
        label: "Bed",
        position: { column: 0, row: 0 },
        approach: { column: 0, row: -1 },
        direction: "down" as const,
        pose: "lying" as const,
        capacity: 1,
        positions: { down: { x: 0.25, y: 0.4 } },
      },
    ],
    actions: [
      {
        id: "rest",
        name: "Rest",
        usePointId: "head",
        usePointIds: ["head"],
        duration: "using" as const,
        characterAction: "lie" as const,
        effects: [
          { kind: "state" as const, text: "Rest", pose: "lying" as const },
        ],
      },
    ],
  };
  const instance = createFurnitureInstance("bed", definition.id, {
    column: 3,
    row: 1,
  });
  const world = withHome(
    {
      ...base,
      furnitureDefinitions: [definition, ...base.furnitureDefinitions.slice(1)],
    },
    (map) => ({ ...map, furniture: [instance] }),
  );
  assert.equal(validateWorld(world, { forPublish: true }).valid, true);
  assert.deepEqual(furnitureUsePointPosition(world, instance, "head"), {
    column: 3,
    row: 1,
  });
  assert.equal(
    connectedFurnitureUseCells(world, "home", instance, { column: 3, row: 1 })
      .length,
    6,
  );
  const approach = furnitureUsePointApproach(world, "home", instance, "head");
  assert.ok(approach);
  assert.equal(isWalkable(world, "home", approach), true);
  assert.notDeepEqual(approach, { column: 3, row: 0 });
  const island = withHome(world, (map) => ({
    ...map,
    tiles: map.tiles.map((tile, index) => {
      const column = index % map.columns;
      const row = Math.floor(index / map.columns);
      return column >= 2 &&
        column <= 5 &&
        row >= 1 &&
        row <= 4 &&
        !(column >= 3 && column <= 4 && row <= 3)
        ? { ...tile, walkableOverride: false }
        : tile;
    }),
  }));
  assert.equal(
    furnitureUsePointApproach(island, "home", instance, "head"),
    null,
  );
  assert.ok(
    validateWorld(island, { forPublish: true }).issues.some(
      (issue) => issue.code === "unreachable_use_point",
    ),
  );
  const twoPoints = {
    ...definition,
    capacity: 1,
    usePoints: [
      ...definition.usePoints,
      { ...definition.usePoints[0]!, id: "foot" },
    ],
  };
  assert.equal(
    canUsePoint(twoPoints, instance.id, "head", owner.memberId, [
      {
        memberId: visitor.memberId,
        furnitureId: instance.id,
        usePointId: "foot",
      },
    ]),
    false,
  );
});

test("wall-mounted interaction areas find adjacent floor without making wall tiles walkable", () => {
  const base = createDefaultWorld(owner.memberId);
  const definition = {
    ...base.furnitureDefinitions[0]!,
    footprint: { columns: 2, rows: 1 },
    renderHeight: 3,
    layer: "wall" as const,
    blocking: false,
    cellRules: [
      { x: 0, y: 0, blocked: false, interactive: true },
      { x: 1, y: 0, blocked: false, interactive: true },
    ],
    usePoints: [
      {
        id: "wall",
        position: { column: 0, row: 0 },
        approach: { column: 0, row: 1 },
        direction: "down" as const,
        pose: "standing" as const,
        capacity: 1,
        positions: { down: { x: 0.25, y: 0.75 } },
      },
    ],
    actions: [],
  };
  const instance = createFurnitureInstance("window", definition.id, {
    column: 3,
    row: 0,
  });
  const world = withHome(
    {
      ...base,
      furnitureDefinitions: [definition, ...base.furnitureDefinitions.slice(1)],
    },
    (map) => ({ ...map, furniture: [instance] }),
  );
  assert.equal(validateWorld(world, { forPublish: true }).valid, true);
  assert.deepEqual(furnitureUsePointApproach(world, "home", instance, "wall"), {
    column: 3,
    row: 1,
  });
  assert.equal(isWalkable(world, "home", { column: 3, row: 0 }), false);
});
