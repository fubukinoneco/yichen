import { parseAnimationAsset } from "./scene/animation.js";
import { furnitureArtAtlas, parseArtAssetReference } from "./scene/art-pack.js";
import { resolveAvatarCharacter } from "./scene/characters.js";
import type * as View from "./scene/types.js";
import {
  mapTilePalette,
  tileId,
  tileKind,
  withMapTileDefinitionImage,
  withSceneTiles,
} from "./scene-tiles.js";
import type * as Data from "./world-model.js";
import { createDefaultWorld, nearestSafePoint } from "./world-model.js";

export { tileId, tileKind, withSceneTiles } from "./scene-tiles.js";

export const SCENE_STYLE_ID = "cozy-rpg-v3";
export const DEFAULT_SCENE_SETTINGS: View.SceneSettings = {
  animations: true,
  weakNetwork: false,
  spriteScale: 1,
  zoom: 1.6,
  lighting: {
    enabled: true,
    shadows: true,
    mode: "auto",
    phase: "noon",
    weather: "sunny",
    weatherEffects: true,
  },
};
export const pointToGrid = (point: View.Point): Data.GridPoint => ({
  column: point.x,
  row: point.y,
});
export const gridToPoint = (point: Data.GridPoint): View.Point => ({
  x: point.column,
  y: point.row,
});
export const poseForAction = (action: View.ActorActionId): Data.Pose =>
  action === "lie"
    ? "lying"
    : action === "sit" || action === "work-seated"
      ? "sitting"
      : action === "walk"
        ? "walking"
        : "standing";
const entries = <T, R>(
  value: Readonly<Record<string, T>> | undefined,
  map: (item: T) => R,
): Record<string, R> =>
  Object.fromEntries(
    Object.entries(value ?? {}).map(([key, item]) => [key, map(item)]),
  );

/** Native documents retain ImageRefs. Only this view adapter speaks scene sprite references. */
export function sceneImage(image: Data.ImageRef): string {
  if (image.kind === "asset") return `asset:${image.assetRef}`;
  if (image.kind === "atlas") {
    if (image.preset) return image.preset;
    if (image.columns === 1 && image.rows === 1) return image.url;
  }
  return `asset:world:${encodeURIComponent(JSON.stringify(image))}`;
}

/** Rehydrate source metadata without a global or cross-workspace asset cache. */
export function worldImageLookup(
  value: unknown,
  imported: ReadonlyMap<string, Data.ImageRef> = new Map(),
): ReadonlyMap<string, Data.ImageRef> {
  const images = new Map<string, Data.ImageRef>();
  const visited = new Set<object>();
  function visit(item: unknown): void {
    if (item === null || typeof item !== "object" || visited.has(item)) return;
    visited.add(item);
    if (Array.isArray(item)) {
      for (const entry of item) visit(entry);
      return;
    }
    const record = item as Record<string, unknown>;
    if (
      ["asset", "atlas", "builtin"].includes(String(record.kind)) &&
      typeof record.width === "number" &&
      typeof record.height === "number"
    ) {
      const image = item as Data.ImageRef;
      const source = sceneImage(image);
      if (!images.has(source)) images.set(source, image);
      return;
    }
    for (const entry of Object.values(record)) visit(entry);
  }
  visit(value);
  for (const [source, image] of imported) images.set(source, image);
  return images;
}

type Mutable<T> = { -readonly [Key in keyof T]: T[Key] };
function setOptional<T extends object, Key extends keyof T>(
  target: T,
  key: Key,
  value: T[Key],
): void {
  if (value === undefined) Reflect.deleteProperty(target, key);
  else target[key] = value;
}
function sameValue(left: unknown, right: unknown): boolean {
  if (Object.is(left, right)) return true;
  if (!left || !right || typeof left !== "object" || typeof right !== "object")
    return false;
  if (Array.isArray(left) || Array.isArray(right)) {
    return (
      Array.isArray(left) &&
      Array.isArray(right) &&
      left.length === right.length &&
      left.every((value, index) => sameValue(value, right[index]))
    );
  }
  const a = left as Record<string, unknown>,
    b = right as Record<string, unknown>;
  const keys = Object.keys(a).filter((key) => a[key] !== undefined);
  return (
    keys.length ===
      Object.keys(b).filter((key) => b[key] !== undefined).length &&
    keys.every((key) => sameValue(a[key], b[key]))
  );
}

export function worldImage(
  source: string,
  imported: ReadonlyMap<string, Data.ImageRef> = new Map(),
  canvasSize?: Readonly<{ width: number; height: number }>,
): Data.ImageRef {
  if (source.startsWith("f:") && furnitureArtAtlas(source.slice(2)))
    source = `art:furniture:${source.slice(2)}:down`;
  const known = imported.get(source);
  if (known) return known;
  if (source.startsWith("asset:world:"))
    return JSON.parse(decodeURIComponent(source.slice(12))) as Data.ImageRef;
  if (source.startsWith("asset:"))
    return {
      kind: "asset",
      assetRef: source.slice(6),
      width: canvasSize?.width ?? 128,
      height: canvasSize?.height ?? 128,
    };
  const art = parseArtAssetReference(source);
  const animated = parseAnimationAsset(source);
  if (art || animated?.kind === "furniture") {
    const atlas = furnitureArtAtlas(art?.key ?? animated!.id);
    if (!atlas) throw new Error("家具预设素材不存在");
    return {
      kind: "atlas",
      url: atlas.atlas.source,
      columns: 1,
      rows: 1,
      column: 0,
      row: 0,
      width: canvasSize?.width ?? 128,
      height: canvasSize?.height ?? 128,
      preset: source,
    };
  }
  if (/^\/pixel-room\/[A-Za-z0-9._/-]+$/.test(source) && !source.includes(".."))
    return {
      kind: "atlas",
      url: source,
      columns: 1,
      rows: 1,
      column: 0,
      row: 0,
      width: canvasSize?.width ?? 128,
      height: canvasSize?.height ?? 128,
    };
  throw new Error(`请先将图片导入房间素材库：${source.slice(0, 80)}`);
}

function sceneClip(clip: Data.Animation): View.AnimationClip {
  return {
    frames: clip.frames.map(sceneImage),
    directions: entries(clip.directions, (frames) => frames.map(sceneImage)),
    frameMs: clip.frameDurationMs,
    playback: clip.loop ? "loop" : "once",
  };
}
function worldClip(
  clip: View.AnimationClip,
  images?: ReadonlyMap<string, Data.ImageRef>,
  previous?: Data.Animation,
  canvasSize?: Readonly<{ width: number; height: number }>,
): Data.Animation {
  const before = previous && sceneClip(previous);
  const next: Mutable<Data.Animation> = {
    ...previous,
    frames:
      previous && sameValue(clip.frames, before?.frames)
        ? previous.frames
        : clip.frames.map((frame) => worldImage(frame, images, canvasSize)),
    frameDurationMs: clip.frameMs,
    loop: clip.playback === "loop",
  };
  if (!previous || !sameValue(clip.directions, before?.directions))
    setOptional(
      next,
      "directions",
      clip.directions &&
        entries(clip.directions, (frames) =>
          frames.map((frame) => worldImage(frame, images, canvasSize)),
        ),
    );
  return next;
}

export function sceneAction(
  action: Data.RoomAction,
  definition: Data.FurnitureDefinition,
): View.FurnitureAction {
  const state = action.effects.find((effect) => effect.kind === "state");
  const shortcut = action.effects.find((effect) => effect.kind === "shortcut");
  const animationId =
    action.animationId ??
    action.effects.find((effect) => effect.kind === "animate")?.animationId;
  const separator = shortcut?.bindingId.indexOf(":") ?? -1;
  return {
    id: action.id,
    label: action.name,
    kind: shortcut
      ? "module"
      : action.effects.some(
            (effect) =>
              effect.kind === "content_add" || effect.kind === "content_view",
          )
        ? "content"
        : animationId && !state
          ? "animation"
          : "status",
    ...(state ? { status: state.text } : {}),
    ...(shortcut
      ? {
          module: shortcut.bindingId.slice(separator + 1),
          moduleKind:
            shortcut.bindingId.slice(0, separator) === "component"
              ? ("component" as const)
              : ("module" as const),
        }
      : {}),
    ...(animationId && definition.animations[animationId]
      ? { animation: sceneClip(definition.animations[animationId]) }
      : {}),
    characterAction:
      action.characterAction ??
      (state?.pose === "sitting"
        ? "sit"
        : state?.pose === "lying"
          ? "lie"
          : state?.pose === "walking"
            ? "walk"
            : undefined),
    characterDirection: action.characterDirection ?? "auto",
    furnitureInFront: action.furnitureInFront ?? false,
    ...(action.usePointIds
      ? { usePointIds: [...action.usePointIds] }
      : action.usePointId
        ? { usePointIds: [action.usePointId] }
        : {}),
  };
}

export function sceneDefinition(
  definition: Data.FurnitureDefinition,
): View.FurnitureDefinition {
  return {
    id: definition.id,
    name: definition.name,
    image: sceneImage(definition.image),
    directionImages: entries(definition.orientationImages, sceneImage),
    width: definition.footprint.columns,
    height: definition.footprint.rows,
    renderHeight: definition.renderHeight ?? definition.footprint.rows + 1,
    blocking: definition.blocking,
    layer: definition.layer ?? "object",
    capacity: definition.capacity ?? 1,
    ...(definition.cellRules
      ? { cellRules: definition.cellRules.map((cell) => ({ ...cell })) }
      : {}),
    ...(definition.shadow ? { shadow: { ...definition.shadow } } : {}),
    ...(definition.light
      ? {
          light: {
            ...definition.light,
            activeActionIds: definition.light.activeActionIds
              ? [...definition.light.activeActionIds]
              : undefined,
          },
        }
      : {}),
    defaultAnimationActionId: definition.defaultAnimationActionId,
    usePoints: definition.usePoints.map((point) => ({
      id: point.id,
      label: point.label ?? point.id,
      positions: point.positions
        ? structuredClone(point.positions)
        : {
            down: {
              x: (point.position.column + 0.5) / definition.footprint.columns,
              y: (point.position.row + 0.5) / definition.footprint.rows,
            },
          },
    })),
    actions: definition.actions.map((action) =>
      sceneAction(action, definition),
    ),
    frames: [],
    frameMs: 1000,
  };
}

export function worldDefinition(
  definition: View.FurnitureDefinition,
  previous?: Data.FurnitureDefinition,
  images?: ReadonlyMap<string, Data.ImageRef>,
): Data.FurnitureDefinition {
  const references = worldImageLookup(previous, images);
  const before = previous && sceneDefinition(previous);
  const animations: Record<string, Data.Animation> = {
    ...previous?.animations,
  };
  function primaryEffects(action: View.FurnitureAction): Data.RoomEffect[] {
    const effects: Data.RoomEffect[] = [];
    if (action.status)
      effects.push({
        kind: "state",
        text: action.status,
        pose: poseForAction(action.characterAction ?? "idle"),
      });
    if (action.kind === "content") effects.push({ kind: "content_view" });
    if (action.kind === "module")
      effects.push({
        kind: "shortcut",
        bindingId: `${action.moduleKind ?? "module"}:${action.module ?? "unbound"}`,
      });
    return effects;
  }
  function animationKey(id: string): string {
    const base = `action:${id}`;
    let key = base,
      suffix = 2;
    while (animations[key]) key = `${base}:${suffix++}`;
    return key;
  }
  const actions = definition.actions.map((action): Data.RoomAction => {
    const old = previous?.actions.find((item) => item.id === action.id);
    const oldView = before?.actions.find((item) => item.id === action.id);
    const oldAnimationId =
      old?.animationId ??
      old?.effects.find((effect) => effect.kind === "animate")?.animationId;
    const animationId =
      oldAnimationId ??
      (action.animation ? animationKey(action.id) : undefined);
    const next: Mutable<Data.RoomAction> = old
      ? { ...old, name: action.label }
      : {
          id: action.id,
          name: action.label,
          usePointId: null,
          duration: "using",
          effects: [],
        };
    let effects: Data.RoomEffect[] = old
      ? [...old.effects]
      : primaryEffects(action);

    // A kind change replaces the primary business effect; unedited composite effects remain native.
    if (old && action.kind !== oldView?.kind)
      effects = [
        ...primaryEffects(action),
        ...effects.filter((effect) => effect.kind === "animate"),
      ];
    else if (old) {
      if (
        action.status !== oldView?.status ||
        action.characterAction !== oldView?.characterAction
      ) {
        const index = effects.findIndex((effect) => effect.kind === "state");
        const current = effects[index];
        if (current?.kind === "state")
          effects[index] = {
            ...current,
            ...(action.status !== oldView?.status
              ? { text: action.status || action.label }
              : {}),
            ...(action.characterAction !== oldView?.characterAction
              ? { pose: poseForAction(action.characterAction ?? "idle") }
              : {}),
          };
        else if (action.status)
          effects.push({
            kind: "state",
            text: action.status,
            pose: poseForAction(action.characterAction ?? "idle"),
          });
      }
      if (
        action.module !== oldView?.module ||
        action.moduleKind !== oldView?.moduleKind
      ) {
        const index = effects.findIndex((effect) => effect.kind === "shortcut");
        if (index >= 0)
          effects[index] = {
            kind: "shortcut",
            bindingId: `${action.moduleKind ?? "module"}:${action.module ?? "unbound"}`,
          };
      }
    }

    if (!old || !sameValue(action.animation, oldView?.animation)) {
      const index = effects.findIndex(
        (effect) =>
          effect.kind === "animate" && effect.animationId === oldAnimationId,
      );
      if (action.animation && animationId) {
        animations[animationId] = worldClip(
          action.animation,
          references,
          previous?.animations[animationId],
        );
        if (index >= 0) effects[index] = { kind: "animate", animationId };
        else if (!oldAnimationId)
          effects.push({ kind: "animate", animationId });
        if (!old || old.animationId !== undefined || !oldAnimationId)
          next.animationId = animationId;
      } else {
        if (index >= 0) effects.splice(index, 1);
        setOptional(next, "animationId", undefined);
      }
    }
    if (!effects.length)
      effects.push({
        kind: "state",
        text: action.label,
        pose: poseForAction(action.characterAction ?? "idle"),
      });
    next.effects = effects;
    if (!old || action.characterAction !== oldView?.characterAction)
      setOptional(next, "characterAction", action.characterAction);
    if (
      !old ||
      (action.characterDirection ?? "auto") !== oldView?.characterDirection
    )
      setOptional(
        next,
        "characterDirection",
        action.characterDirection ?? "auto",
      );
    if (
      !old ||
      (action.furnitureInFront ?? false) !== oldView?.furnitureInFront
    )
      setOptional(next, "furnitureInFront", action.furnitureInFront ?? false);
    if (!old || !sameValue(action.usePointIds, oldView?.usePointIds)) {
      next.usePointId = null;
      setOptional(next, "usePointIds", action.usePointIds);
    }
    return next;
  });
  const supported = new Set(
    previous?.supportedOrientations ??
      (["down", "left", "up", "right"] as const),
  );
  for (const direction of Object.keys(
    definition.directionImages ?? {},
  ) as View.Direction[])
    if (before && before.directionImages?.[direction] === undefined)
      supported.add(direction);
  const next: Mutable<Data.FurnitureDefinition> = {
    ...previous,
    id: definition.id,
    version: previous?.version ?? 1,
    name: definition.name,
    category: previous?.category ?? "custom",
    footprint: { columns: definition.width, rows: definition.height },
    blocking: definition.blocking,
    image: worldImage(definition.image, references),
    anchor: previous?.anchor ?? { x: 0.5, y: 1 },
    animations,
    supportedOrientations: [...supported],
    orientationImages: entries(definition.directionImages, (image) =>
      worldImage(image, references),
    ),
    usePoints: (definition.usePoints ?? []).map((point): Data.UsePoint => {
      const old = previous?.usePoints.find((item) => item.id === point.id);
      const oldView = before?.usePoints?.find((item) => item.id === point.id);
      if (old)
        return {
          ...old,
          ...(point.label !== oldView?.label ? { label: point.label } : {}),
          ...(!sameValue(point.positions, oldView?.positions)
            ? { positions: structuredClone(point.positions) }
            : {}),
        };
      return {
        id: point.id,
        label: point.label,
        positions: structuredClone(point.positions),
        position: { column: 0, row: 0 },
        approach: { column: 0, row: definition.height },
        direction: "down",
        pose: "sitting",
        capacity: 1,
      };
    }),
    actions,
  };
  if (!previous || definition.renderHeight !== before?.renderHeight)
    next.renderHeight = definition.renderHeight ?? definition.height;
  if (!previous || (definition.layer ?? "object") !== before?.layer)
    next.layer = definition.layer ?? "object";
  if (!previous || (definition.capacity ?? 1) !== before?.capacity)
    next.capacity = definition.capacity ?? 1;
  for (const key of [
    "cellRules",
    "shadow",
    "defaultAnimationActionId",
  ] as const)
    if (!previous || !sameValue(definition[key], before?.[key]))
      setOptional(next, key, definition[key]);
  if (!previous || !sameValue(definition.light, before?.light))
    setOptional(
      next,
      "light",
      definition.light && {
        enabled: definition.light.enabled,
        kind: definition.light.kind,
        color: definition.light.color,
        radius: definition.light.radius,
        intensity: definition.light.intensity,
        ...(definition.light.cell ? { cell: definition.light.cell } : {}),
        ...(definition.light.activeActionIds
          ? { activeActionIds: definition.light.activeActionIds }
          : {}),
      },
    );
  return next;
}

export function sceneAvatar(avatar: Data.Avatar): View.Avatar {
  return {
    id: avatar.id,
    sprite: avatar.id,
    name: avatar.name,
    accent: "#5c8f8d",
    characterId: avatar.characterId,
    customImage: sceneImage(avatar.image),
    directionImages: entries(avatar.directionImages, sceneImage),
    animations: entries(avatar.characterAnimations, sceneClip),
    contactPoints: structuredClone(avatar.contactPoints),
    canvasSize: { width: avatar.image.width, height: avatar.image.height },
  };
}
export function worldAvatar(
  avatar: View.Avatar,
  ownerId: string,
  characters: View.CharacterDefinition[],
  images?: ReadonlyMap<string, Data.ImageRef>,
  previous?: Data.Avatar,
): Data.Avatar {
  const resolved = resolveAvatarCharacter(avatar, characters);
  const before =
    previous && resolveAvatarCharacter(sceneAvatar(previous), characters);
  const references = worldImageLookup(previous, images);
  const changedCharacter =
    !previous || avatar.characterId !== before?.characterId;
  const next: Mutable<Data.Avatar> = {
    ...previous,
    id: avatar.id,
    ownerId,
    name: avatar.name,
    image:
      previous &&
      !changedCharacter &&
      sameValue(resolved.customImage, before?.customImage) &&
      sameValue(resolved.canvasSize, before?.canvasSize)
        ? previous.image
        : {
            ...worldImage(
              resolved.customImage!,
              references,
              resolved.canvasSize,
            ),
            ...(resolved.canvasSize ?? {}),
          },
    anchor: previous?.anchor ?? { x: 0.5, y: 1 },
    headAnchor: previous?.headAnchor ?? { x: 0.5, y: 0 },
    poses: previous?.poses ?? {},
  };
  if (changedCharacter) setOptional(next, "characterId", avatar.characterId);
  if (
    changedCharacter ||
    !sameValue(resolved.directionImages, before?.directionImages)
  )
    setOptional(
      next,
      "directionImages",
      resolved.directionImages &&
        entries(resolved.directionImages, (image) =>
          worldImage(image, references, resolved.canvasSize),
        ),
    );
  if (changedCharacter || !sameValue(resolved.animations, before?.animations))
    setOptional(
      next,
      "characterAnimations",
      resolved.animations &&
        worldCharacterClips(
          resolved.animations,
          references,
          previous?.characterAnimations,
          resolved.canvasSize,
        ),
    );
  if (
    changedCharacter ||
    !sameValue(resolved.contactPoints, before?.contactPoints)
  )
    setOptional(next, "contactPoints", resolved.contactPoints);
  return next;
}
function worldCharacterClips(
  clips: NonNullable<View.CharacterDefinition["animations"]>,
  images: ReadonlyMap<string, Data.ImageRef>,
  previous: Data.CharacterDefinition["characterAnimations"],
  canvasSize: View.CharacterDefinition["canvasSize"],
): NonNullable<Data.CharacterDefinition["characterAnimations"]> {
  return Object.fromEntries(
    Object.entries(clips).map(([action, clip]) => [
      action,
      worldClip(
        clip,
        images,
        previous?.[action as View.ActorActionId],
        canvasSize,
      ),
    ]),
  );
}
export function sceneCharacter(
  character: Data.CharacterDefinition,
): View.CharacterDefinition {
  return {
    id: character.id,
    name: character.name,
    image: sceneImage(character.image),
    directionImages: entries(character.directionImages, sceneImage),
    animations: entries(character.characterAnimations, sceneClip),
    contactPoints: structuredClone(character.contactPoints),
    canvasSize: {
      width: character.image.width,
      height: character.image.height,
    },
  };
}
export function worldCharacter(
  character: View.CharacterDefinition,
  ownerId: string,
  images?: ReadonlyMap<string, Data.ImageRef>,
  previous?: Data.CharacterDefinition,
): Data.CharacterDefinition {
  const before = previous && sceneCharacter(previous);
  const references = worldImageLookup(previous, images);
  const next: Mutable<Data.CharacterDefinition> = {
    ...previous,
    id: character.id,
    ownerId,
    name: character.name,
    image: {
      ...worldImage(character.image, references, character.canvasSize),
      ...(character.canvasSize ?? {}),
    },
  };
  if (
    !previous ||
    !sameValue(character.directionImages, before?.directionImages)
  )
    setOptional(
      next,
      "directionImages",
      character.directionImages &&
        entries(character.directionImages, (image) =>
          worldImage(image, references, character.canvasSize),
        ),
    );
  if (!previous || !sameValue(character.animations, before?.animations))
    setOptional(
      next,
      "characterAnimations",
      character.animations &&
        worldCharacterClips(
          character.animations,
          references,
          previous?.characterAnimations,
          character.canvasSize,
        ),
    );
  if (!previous || !sameValue(character.contactPoints, before?.contactPoints))
    setOptional(next, "contactPoints", character.contactPoints);
  return next;
}

export function withMapTileImage(
  world: Data.World,
  mapId: string,
  kind: View.TileKind,
  source?: string,
  images?: ReadonlyMap<string, Data.ImageRef>,
  immutableDefinitions = false,
): Data.World {
  return withMapTileDefinitionImage(
    world,
    mapId,
    kind,
    source ? worldImage(source, worldImageLookup(world, images)) : undefined,
    immutableDefinitions,
  );
}

export function worldToScene(
  world: Data.World,
  mapId: string,
  settings = DEFAULT_SCENE_SETTINGS,
): View.SceneDocument {
  const tileDefinitions = new Map(
    world.tileDefinitions.map((tile) => [tile.id, tile]),
  );
  const definitions = world.furnitureDefinitions.map(sceneDefinition);
  const nativeDefinitions = new Map(
    world.furnitureDefinitions.map((definition) => [definition.id, definition]),
  );
  const tileImages: View.SceneDocument["tileImages"] = {};
  const activeMap = world.maps.find((map) => map.id === mapId);
  if (activeMap)
    for (const [kind, definition] of mapTilePalette(world, activeMap))
      if (definition.image.kind !== "builtin")
        tileImages[kind] = sceneImage(definition.image);
  return {
    version: 1,
    definitions,
    tileImages,
    settings: {
      ...settings,
      lighting:
        world.maps.find((map) => map.id === mapId)?.lighting ??
        settings.lighting,
    },
    avatars: world.avatars.map(sceneAvatar),
    characters: (world.characterDefinitions ?? []).map(sceneCharacter),
    maps: world.maps.map((map) => ({
      id: map.id,
      name: map.name,
      width: map.columns,
      height: map.rows,
      ownerId:
        map.ownership.kind === "public" ? "public" : map.ownership.ownerId,
      outdoor: map.outdoor ?? map.id === "yard",
      wallHeight: map.wallHeight ?? 3,
      tiles: map.tiles.map((tile) =>
        tileKind(tileDefinitions.get(tile.definitionId)),
      ),
      portals: map.portals.map((portal) => ({
        id: portal.id,
        ...gridToPoint(portal.position),
        targetMapId: portal.targetMapId,
        arrival: gridToPoint(portal.targetPosition),
        name: portal.label,
        ...(portal.pairedPortalId
          ? { pairedPortalId: portal.pairedPortalId }
          : {}),
      })),
      furniture: map.furniture.map((instance) => ({
        id: instance.id,
        definitionId: instance.definitionId,
        ...gridToPoint(instance.position),
        direction: instance.orientation,
        actions:
          instance.actions === null
            ? null
            : instance.actions.map((action) =>
                sceneAction(
                  action,
                  nativeDefinitions.get(instance.definitionId)!,
                ),
              ),
        contents: instance.content.flatMap<View.SharedContent>((entry) =>
          entry.content.kind === "text"
            ? [
                {
                  id: entry.id,
                  kind: "note" as const,
                  title: entry.content.text.slice(0, 40),
                  value: entry.content.text,
                  by: entry.authorName,
                  at: Date.parse(entry.createdAt),
                },
              ]
            : entry.content.kind === "web"
              ? [
                  {
                    id: entry.id,
                    kind: "link" as const,
                    title: entry.content.title,
                    value: entry.content.url,
                    by: entry.authorName,
                    at: Date.parse(entry.createdAt),
                  },
                ]
              : entry.content.kind === "image"
                ? [
                    {
                      id: entry.id,
                      kind: "image" as const,
                      title: entry.content.displayName,
                      value: `asset:${entry.content.assetRef}`,
                      by: entry.authorName,
                      at: Date.parse(entry.createdAt),
                    },
                  ]
                : [],
        ),
        currentContentId: instance.currentContentId ?? undefined,
        switchedBy: instance.switchedBy?.displayName,
      })),
    })),
  };
}

export function applySceneMap(
  world: Data.World,
  map: View.RoomMap,
): Data.World {
  const previous = world.maps.find((item) => item.id === map.id);
  const tilePalette = previous && mapTilePalette(world, previous, "paint");
  const next: Data.RoomMap = {
    id: map.id,
    name: map.name,
    ownership:
      previous?.ownership ??
      (map.ownerId === "public"
        ? { kind: "public" }
        : { kind: "personal", ownerId: map.ownerId }),
    columns: map.width,
    rows: map.height,
    outdoor: map.outdoor,
    wallHeight: map.wallHeight ?? 3,
    entry: previous?.entry ?? { column: 2, row: 3 },
    ...(previous?.lighting ? { lighting: previous.lighting } : {}),
    tiles: map.tiles.map((kind, index) => {
      const old = previous?.tiles[index];
      return old &&
        tileKind(
          world.tileDefinitions.find((tile) => tile.id === old.definitionId),
        ) === kind
        ? old
        : {
            definitionId: tilePalette?.get(kind)?.id ?? tileId(kind),
            walkableOverride: null,
          };
    }),
    portals: map.portals.map((portal) => ({
      id: portal.id,
      position: { column: portal.x, row: portal.y },
      targetMapId: portal.targetMapId,
      targetPosition: pointToGrid(portal.arrival),
      label: portal.name,
      ...(portal.pairedPortalId
        ? { pairedPortalId: portal.pairedPortalId }
        : {}),
    })),
    furniture: map.furniture.map((item) => {
      const old = previous?.furniture.find(
        (instance) => instance.id === item.id,
      );
      return {
        id: item.id,
        definitionId: item.definitionId,
        definitionVersion:
          world.furnitureDefinitions.find(
            (definition) => definition.id === item.definitionId,
          )?.version ?? 1,
        position: { column: item.x, row: item.y },
        orientation: item.direction ?? "down",
        blockingOverride: old?.blockingOverride ?? null,
        actions: old?.actions ?? null,
        content: old?.content ?? [],
        currentContentId: old?.currentContentId ?? null,
        switchedBy: old?.switchedBy ?? null,
      };
    }),
  };
  return {
    ...world,
    maps: previous
      ? world.maps.map((item) => (item.id === map.id ? next : item))
      : [...world.maps, next],
  };
}

/** Called only for new worlds or an explicit user-requested preset replacement. */
export function scenePresetWorld(
  preset: View.SceneDocument,
  ownerId: string,
  server: boolean,
  base = createDefaultWorld(ownerId),
): Data.World {
  let world: Data.World = withSceneTiles({
    ...base,
    maps: [],
    tileDefinitions: [],
    furnitureDefinitions: preset.definitions.map((definition) =>
      worldDefinition(definition),
    ),
    stylePackId: SCENE_STYLE_ID,
    avatars: [],
    characterDefinitions: [],
  });
  for (const map of preset.maps)
    world = applySceneMap(world, {
      ...map,
      ownerId: server && map.ownerId === "public" ? "public" : ownerId,
    });
  world = {
    ...world,
    maps: world.maps.map((map) => ({
      ...map,
      entry:
        nearestSafePoint(world, map.id, { column: 10, row: 13 }, true) ??
        map.entry,
      lighting: {
        ...DEFAULT_SCENE_SETTINGS.lighting!,
        weather: "sunny",
        weatherEffects: true,
      },
    })),
  };
  const avatar = (id: string, name: string, characterId: string) =>
    worldAvatar(
      { id, sprite: id, name, characterId, accent: "#5a9690" },
      ownerId,
      preset.characters ?? [],
    );
  return {
    ...world,
    avatars: server
      ? []
      : [
          avatar("owner", "我", "builtin:campus-boy-shirt"),
          avatar("beichen", "北辰", "builtin:campus-boy-hoodie"),
        ],
  };
}
