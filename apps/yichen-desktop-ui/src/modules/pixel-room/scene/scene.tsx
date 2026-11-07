import { ArrowUp } from "lucide-react";
import type {
  CSSProperties,
  KeyboardEvent,
  MouseEvent,
  PointerEvent as ReactPointerEvent,
} from "react";
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { actorActionFor } from "./animation.js";
import { getAnimationDiagnostics, useClipFrame } from "./animation-hooks.js";
import { officialTerrainRect, officialTileSource } from "./art-pack.js";
import { useSceneAssets } from "./asset-provider.js";
import type { SpriteBitmap } from "./assets.js";
import {
  acquireTileImage,
  getAssetDiagnostics,
  resolveAvatarSprite,
  resolveFrameSprite,
  resolveFurnitureSprite,
} from "./assets.js";
import { wallAttachmentDepth } from "./autotile.js";
import {
  avatarAnimationClip,
  avatarCanvasSize,
  avatarStaticImage,
  getCharacterLibrary,
  resolveAvatarCharacter,
} from "./characters.js";
import {
  actorArtDepth,
  actorTriggersAutoOcclusion,
  actorUsesFurniture,
  furnitureDepth,
} from "./furniture-depth.js";
import { furnitureStaticVisual } from "./furniture-visual.js";
import { drawGrassGround } from "./grass.js";
import { effectiveLighting, indoorCell, PHASE_STYLE } from "./lighting.js";
import {
  getLightingDiagnostics,
  LightLayer,
  ShadowLayer,
  useLightingPhase,
} from "./lighting-layer.js";
import { definitionFor, furnitureAt } from "./model.js";
import {
  activeWalkStep,
  WALK_ANIMATION_CYCLE_MS,
  WALK_STEP_MS,
} from "./movement.js";
import {
  sceneClickCommand,
  scenePointerIntent,
  sceneTouchCommand,
} from "./scene-input.js";
import {
  layoutSpeechBubbles,
  projectSpriteBody,
  type SpriteGeometry,
} from "./screen-space.js";
import {
  furnitureCells,
  furniturePointGroundPosition,
  furniturePointWorldPosition,
  occludesActor,
  orientedDefinition,
  visualBounds,
  WALL_HEIGHT,
} from "./spatial.js";
import type {
  Actor,
  Avatar,
  Direction,
  Furniture,
  FurnitureDefinition,
  Point,
  RoomMap,
  SceneProps,
  TileKind,
} from "./types.js";
import { actorVisualPosition } from "./use-point-alignment.js";
import { actionUsePoints } from "./use-points.js";
import { getWallDiagnostics, WallLayer } from "./walls.js";
import {
  getWeatherDiagnostics,
  OutdoorWeatherLayer,
  WeatherFrame,
} from "./weather-layer.js";
import { getWindowLightDiagnostics, WindowLightLayer } from "./window-light.js";
import "./scene.css";

const TILE = 32;
const diagnostics = {
  floorDraws: 0,
  wallDraws: 0,
  mountedScenes: 0,
  animationTimers: 0,
};

export function getSceneDiagnostics() {
  const animations = getAnimationDiagnostics();
  return {
    ...diagnostics,
    ...getLightingDiagnostics(),
    ...getWeatherDiagnostics(),
    ...getWindowLightDiagnostics(),
    ...getWallDiagnostics(),
    ...getAssetDiagnostics(),
    animationTimers: animations.activeTimers,
    animationSubscriptions: animations.subscriptions,
    animationFrameUpdates: animations.frameUpdates,
  };
}

function useBitmap(
  key: string,
  resolve: () => Promise<SpriteBitmap>,
  owner?: number,
) {
  const [result, setResult] = useState<{
    sprite: SpriteBitmap;
    owner: number | undefined;
  } | null>(null);
  const resolver = useRef(resolve);
  resolver.current = resolve;
  // biome-ignore lint/correctness/useExhaustiveDependencies: The explicit sprite key drives replacement; the latest resolver is held in a ref to avoid restarting image decodes on every actor frame.
  useEffect(() => {
    let current = true;
    resolver
      .current()
      .then((bitmap) => {
        if (current) setResult({ sprite: bitmap, owner });
      })
      .catch(() => undefined);
    return () => {
      current = false;
    };
  }, [key, owner]);
  // Keep the visible frame until its replacement is decoded; never insert a loading tile between frames.
  return result?.owner === owner ? (result?.sprite ?? null) : null;
}

export function SpriteThumb({
  image,
  className = "",
  name = "",
  frame = false,
}: {
  image: string;
  className?: string | undefined;
  name?: string | undefined;
  frame?: boolean | undefined;
}) {
  const assets = useSceneAssets();
  const sprite = useBitmap(
    `${frame}:${image}`,
    () =>
      frame
        ? resolveFrameSprite(
            image,
            "furniture",
            undefined,
            "down",
            false,
            assets,
          )
        : resolveFurnitureSprite(image, assets),
    assets?.cacheId,
  );
  return (
    <span
      className={`pixel-scene-sprite-thumb ${className}`}
      data-fallback={sprite?.fallback || undefined}
    >
      {sprite ? (
        <img src={sprite.src} alt={name} draggable={false} />
      ) : (
        <span className="pixel-scene-sprite-loading" aria-hidden="true" />
      )}
    </span>
  );
}

export function SpriteAvatar({
  avatar,
  size = 32,
  direction = "down",
  image,
  onSprite,
}: {
  avatar: Avatar;
  size?: number | undefined;
  direction?: Direction | undefined;
  image?: string | undefined;
  onSprite?: ((sprite: SpriteBitmap) => void) | undefined;
}) {
  const assets = useSceneAssets();
  const source = image ?? avatarStaticImage(avatar, direction);
  const key = `${source || avatar.sprite}:${direction}:${avatar.characterId ?? "static"}`;
  const sprite = useBitmap(
    key,
    () =>
      source
        ? resolveFrameSprite(source, "avatar", avatar, direction, false, assets)
        : resolveAvatarSprite(avatar, direction, assets),
    assets?.cacheId,
  );
  useEffect(() => {
    if (sprite) onSprite?.(sprite);
  }, [sprite, onSprite]);
  return (
    <span
      className="pixel-scene-sprite-avatar"
      style={{ width: size, height: size }}
      data-character-id={avatar.characterId}
      data-direction={direction}
      data-fallback={sprite?.fallback || undefined}
    >
      {sprite ? (
        <img src={sprite.src} alt={avatar.name} draggable={false} />
      ) : (
        <span className="pixel-scene-sprite-loading" aria-hidden="true" />
      )}
    </span>
  );
}

function FurnitureAnimation({
  item,
  definition,
  enabled,
  trigger,
}: {
  item: Furniture;
  definition: FurnitureDefinition;
  enabled: boolean;
  trigger?: number | undefined;
}) {
  const clip = definition.actions.find(
    (action) => action.id === item.stateActionId,
  )?.animation;
  const result = useClipFrame(clip, item.direction ?? "down", {
    enabled,
    restartKey: trigger,
    holdLast: clip?.playback === "once" && !trigger,
  });
  const base = furnitureStaticVisual(definition, item.direction ?? "down");
  const image = result.image ?? base.image;
  return (
    <span
      data-animation-frame={result.index}
      data-animation-state={item.stateActionId ?? ""}
      data-direction={item.direction ?? "down"}
      data-static-source={base.image}
    >
      <SpriteThumb
        image={image}
        name={definition.name}
        frame={Boolean(result.image) || base.frame}
      />
    </span>
  );
}

function ActorAnimation({
  actor,
  avatar,
  size,
  enabled,
  onSprite,
}: {
  actor: Actor;
  avatar: Avatar;
  size: number;
  enabled: boolean;
  onSprite: (actorId: string, sprite: SpriteBitmap) => void;
}) {
  const action = actorActionFor(actor);
  const clip = useMemo(
    () => avatarAnimationClip(avatar, action, actor.direction),
    [avatar, action, actor.direction],
  );
  const result = useClipFrame(clip, actor.direction, {
    enabled,
    ...(action === "walk" ? { cycleDurationMs: WALK_ANIMATION_CYCLE_MS } : {}),
  });
  const reportSprite = useCallback(
    (sprite: SpriteBitmap) => onSprite(actor.id, sprite),
    [actor.id, onSprite],
  );
  return (
    <span
      data-animation-frame={result.index}
      data-action={action}
      data-direction={actor.direction}
    >
      <SpriteAvatar
        avatar={avatar}
        size={size}
        direction={actor.direction}
        image={result.image}
        onSprite={reportSprite}
      />
    </span>
  );
}

function tileAt(map: RoomMap, x: number, y: number) {
  return map.tiles[y * map.width + x];
}

function drawTile(
  c: CanvasRenderingContext2D,
  kind: TileKind,
  x: number,
  y: number,
  _map: RoomMap,
) {
  if (kind === "grass") {
    drawGrassGround(c, x, y);
    return;
  }
  const px = x * TILE;
  const py = y * TILE;
  const seed = (x * 17 + y * 29) % 7;
  const rect = (
    left: number,
    top: number,
    width: number,
    height: number,
    color: string,
  ) => {
    c.fillStyle = color;
    c.fillRect(px + left, py + top, width, height);
  };
  if (kind === "wood") {
    rect(0, 0, 32, 32, "#dec292");
    for (let row = 0; row < 4; row += 1) {
      const offset = (row + y) % 2 ? 12 : 24;
      rect(0, row * 8, 32, 1, "#bf9f72");
      rect(0, row * 8 + 1, 32, 1, "#ead2ac");
      rect(offset, row * 8 + 1, 1, 7, "#c5a678");
      if ((seed + row) % 3 === 0)
        rect((seed * 3 + row * 7) % 22, row * 8 + 5, 8, 1, "#d2b281");
    }
  } else if (kind === "wall") {
    rect(0, 0, 32, 32, "#8b8173");
    rect(0, 28, 32, 4, "#62584d");
  } else if (kind === "stone") {
    rect(0, 0, 32, 32, "#adbcb7");
    for (let row = 0; row < 2; row += 1) {
      const shift = (row + y) % 2 ? 0 : 8;
      rect(0, row * 16, 32, 1, "#8fa49d");
      rect(0, row * 16 + 1, 32, 1, "#ced6cc");
      rect(shift, row * 16 + 1, 1, 15, "#8fa49d");
      rect(shift + 16, row * 16 + 1, 1, 15, "#8fa49d");
      rect(shift + 3, row * 16 + 8, 7, 1, "#bfcac0");
    }
  } else if (kind === "water") {
    rect(0, 0, 32, 32, "#609bc4");
    rect(0, 0, 32, 1, "#4b8bb9");
    rect(3 + seed, 8, 10, 2, "#97cbdc");
    rect(17 - seed, 24, 9, 2, "#9bd0df");
    rect(12, 16, 7, 1, "#4e8bb6");
  } else if (kind === "sand") {
    rect(0, 0, 32, 32, "#e1d8b1");
    rect(3 + seed, 9, 2, 1, "#beb890");
    rect(22 - seed, 21, 3, 1, "#c3bc95");
    rect(12, 27, 1, 1, "#f1e9c9");
  } else {
    rect(0, 0, 32, 32, "#83b678");
    rect(2 + seed, 4, 4, 2, "#97c884");
    rect(15 - seed, 21, 5, 2, "#6d9f66");
    rect(25 - seed, 10, 2, 3, "#75a96b");
    rect(10 + seed, 28, 3, 1, "#a0cb88");
    if (kind === "flower") {
      const flower = (fx: number, fy: number, color: string) => {
        rect(fx + 2, fy + 2, 1, 6, "#5f9b5d");
        rect(fx, fy + 1, 5, 2, color);
        rect(fx + 1, fy, 3, 4, color);
        rect(fx + 2, fy + 1, 1, 2, "#edcd55");
      };
      flower(5, 8, "#f9f5df");
      flower(20, 20, "#ecc6ca");
    }
  }
}

function Floor({
  map,
  tileImages,
}: {
  map: RoomMap;
  tileImages?: Partial<Record<TileKind, string>> | undefined;
}) {
  const assets = useSceneAssets();
  const element = useRef<HTMLCanvasElement>(null);
  const terrainKey = useMemo(() => map.tiles.join(","), [map.tiles]);
  const presentKinds = useMemo(
    () => [...new Set(map.tiles)].filter((kind) => kind !== "wall").sort(),
    [map.tiles],
  );
  const imageKey = useMemo(
    () =>
      JSON.stringify(
        presentKinds.map((kind) => [
          kind,
          tileImages?.[kind] ?? officialTileSource(kind) ?? "",
        ]),
      ),
    [presentKinds, tileImages],
  );
  // biome-ignore lint/correctness/useExhaustiveDependencies: Complete terrain and image signatures prevent floor rebakes and asset lease churn from presence-only map updates.
  useEffect(() => {
    const c = element.current?.getContext("2d");
    if (!c) return;
    let current = true;
    const loaded = new Map<TileKind, HTMLImageElement>();
    const sources = new Map<string, TileKind[]>();
    for (const kind of presentKinds) {
      const src = tileImages?.[kind] ?? officialTileSource(kind);
      if (!src) continue;
      const kinds = sources.get(src) ?? [];
      kinds.push(kind);
      sources.set(src, kinds);
    }
    const leases = [...sources].map(([src, kinds]) => {
      const lease = acquireTileImage(src, assets);
      if (lease.image) {
        for (const kind of kinds) loaded.set(kind, lease.image);
      } else {
        lease.ready.then((image) => {
          if (!current || !image) return;
          for (const kind of kinds) loaded.set(kind, image);
          draw();
        });
      }
      return lease;
    });
    c.imageSmoothingEnabled = false;
    function draw() {
      if (!current || !c) return;
      for (let y = 0; y < map.height; y += 1) {
        for (let x = 0; x < map.width; x += 1) {
          const kind = tileAt(map, x, y) ?? "grass";
          drawTile(c, kind, x, y, map);
          const image = kind === "wall" ? undefined : loaded.get(kind);
          if (image) {
            const rect = tileImages?.[kind]
              ? null
              : officialTerrainRect(
                  kind,
                  image.naturalWidth,
                  image.naturalHeight,
                  x,
                  y,
                );
            if (rect)
              c.drawImage(
                image,
                rect.x,
                rect.y,
                rect.width,
                rect.height,
                x * TILE,
                y * TILE,
                TILE,
                TILE,
              );
            else c.drawImage(image, x * TILE, y * TILE, TILE, TILE);
          }
        }
      }
      diagnostics.floorDraws += 1;
    }
    draw();
    return () => {
      current = false;
      for (const lease of leases) lease.release();
    };
  }, [map.id, terrainKey, map.width, map.height, imageKey, assets]);
  return (
    <canvas
      className="pixel-scene-floor"
      ref={element}
      width={map.width * TILE}
      height={map.height * TILE}
      aria-hidden="true"
      tabIndex={-1}
    />
  );
}

function CellOverlays({ definition }: { definition: FurnitureDefinition }) {
  return (
    <>
      {furnitureCells(definition).map((cell) => (
        <span
          key={`${cell.x}:${cell.y}`}
          className={`pixel-scene-cell-rule ${cell.blocked ? "pixel-scene-cell-rule--blocked" : "pixel-scene-cell-rule--passable"} ${cell.interactive ? "pixel-scene-cell-rule--interactive" : ""}`}
          data-blocked={cell.blocked}
          data-interactive={cell.interactive}
          style={{
            left: cell.x * TILE,
            top: cell.y * TILE,
            width: TILE,
            height: TILE,
          }}
          aria-hidden="true"
        />
      ))}
    </>
  );
}

export function Scene(props: SceneProps) {
  const { document: world, map, editor, actors, viewerId, paused } = props;
  const assets = useSceneAssets();
  const geometryScope = `${assets?.cacheId ?? "builtin"}:${map.id}`;
  const [spriteGeometries, setSpriteGeometries] = useState<{
    scope: string;
    entries: Map<string, SpriteGeometry>;
  }>(() => ({ scope: geometryScope, entries: new Map() }));
  const reportActorSprite = useCallback(
    (id: string, sprite: SpriteBitmap) => {
      setSpriteGeometries((current) => {
        const previous =
          current.scope === geometryScope ? current.entries.get(id) : undefined;
        const a = previous?.visibleBounds,
          b = sprite.visibleBounds;
        if (
          previous?.width === sprite.width &&
          previous.height === sprite.height &&
          a?.x === b?.x &&
          a?.y === b?.y &&
          a?.width === b?.width &&
          a?.height === b?.height
        )
          return current;
        const entries = new Map(
          current.scope === geometryScope ? current.entries : [],
        );
        entries.set(id, {
          width: sprite.width,
          height: sprite.height,
          visibleBounds: sprite.visibleBounds,
        });
        return { scope: geometryScope, entries };
      });
    },
    [geometryScope],
  );
  const viewport = useRef<HTMLDivElement>(null);
  const mapElement = useRef<HTMLDivElement>(null);
  const previousLayout = useRef<{
    mapId: string;
    scale: number;
    mapLeft: number;
    mapTop: number;
    width: number;
    height: number;
  } | null>(null);
  const pan = useRef<{
    pointerId: number;
    pointerType: string;
    mapId: string;
    x: number;
    y: number;
    left: number;
    top: number;
    moved: boolean;
    target: HTMLElement;
  } | null>(null);
  const tap = useRef<{ time: number; x: number; y: number } | null>(null);
  const pointerType = useRef("mouse");
  const wheelAnchor = useRef<{
    mapId: string;
    zoom: number;
    worldX: number;
    worldY: number;
    x: number;
    y: number;
  } | null>(null);
  const [viewportSize, setViewportSize] = useState({ width: 800, height: 650 });
  const [panning, setPanning] = useState(false);
  const [hover, setHover] = useState<Point | null>(null);
  const stopPan = useCallback(() => {
    const pointerId = pan.current?.pointerId;
    pan.current = null;
    if (
      pointerId !== undefined &&
      viewport.current?.hasPointerCapture(pointerId)
    )
      viewport.current.releasePointerCapture(pointerId);
    setPanning(false);
  }, []);
  const mapWidth = map.width * TILE;
  const mapHeight = map.height * TILE;
  const definitions = useMemo(
    () => new Map(world.definitions.map((item) => [item.id, item])),
    [world.definitions],
  );
  const avatarById = useMemo(() => {
    const library = getCharacterLibrary({ characters: world.characters });
    return new Map(
      world.avatars.map((avatar) => [
        avatar.id,
        resolveAvatarCharacter(avatar, library),
      ]),
    );
  }, [world.avatars, world.characters]);
  const wallHeight = map.wallHeight ?? WALL_HEIGHT;
  const animate =
    world.settings.animations && !world.settings.weakNetwork && !paused;
  const lightingPhase = useLightingPhase(world.settings, paused, props.clock);
  const lighting = effectiveLighting(world.settings);
  const zoom = Math.max(0.75, Math.min(2, world.settings.zoom));
  const scale = 2 * zoom;
  const surfaceWidth = Math.max(
    viewportSize.width,
    Math.ceil(mapWidth * scale + 48 - 0.000001),
  );
  const topPadding = (wallHeight - 1) * TILE * scale + 36;
  const bottomPadding = 36;
  const surfaceHeight = Math.max(
    viewportSize.height,
    Math.ceil(mapHeight * scale + topPadding + bottomPadding - 0.000001),
  );
  const mapLeft = (surfaceWidth - mapWidth * scale) / 2;
  const mapTop =
    (surfaceHeight - mapHeight * scale + topPadding - bottomPadding) / 2;
  const cursor = props.highlighted ?? hover;
  const viewer = actors.find(
    (item) => item.id === viewerId && item.mapId === map.id,
  );
  const initialFocus = useRef(viewer);
  initialFocus.current = viewer;
  const camera = useRef({ zoom, mapId: map.id, onZoom: props.onZoom });
  camera.current = { zoom, mapId: map.id, onZoom: props.onZoom };
  const roomActors = useMemo(
    () => actors.filter((actor) => actor.mapId === map.id),
    [actors, map.id],
  );
  const speechById = useMemo(
    () => new Map(props.speech.map((item) => [item.actorId, item])),
    [props.speech],
  );
  const spriteSize =
    64 * Math.max(0.8, Math.min(1.5, world.settings.spriteScale));
  const actorVisuals = useMemo(
    () =>
      new Map(
        roomActors.map((actor) => {
          const avatar = avatarById.get(actor.id);
          return [
            actor.id,
            avatar
              ? actorVisualPosition(
                  actor,
                  avatar,
                  map,
                  definitions,
                  spriteSize,
                  TILE,
                )
              : {
                  x: (actor.position.x + 0.5) * TILE - spriteSize / 2,
                  y: (actor.position.y + 1) * TILE - spriteSize,
                },
          ];
        }),
      ),
    [roomActors, avatarById, map, definitions, spriteSize],
  );
  // Point alignment is local to its owner, never an occlusion input for nearby objects.
  const occlusionActors = useMemo(
    () => roomActors.filter(actorTriggersAutoOcclusion),
    [roomActors],
  );
  const actorBodies = useMemo(
    () =>
      new Map(
        roomActors.map((actor) => {
          const avatar = avatarById.get(actor.id);
          const sprite =
            spriteGeometries.scope === geometryScope &&
            spriteGeometries.entries.get(actor.id);
          return [
            actor.id,
            projectSpriteBody(
              actorVisuals.get(actor.id)!,
              spriteSize,
              sprite ||
                (avatar
                  ? avatarCanvasSize(avatar)
                  : { width: 128, height: 128 }),
            ),
          ];
        }),
      ),
    [
      roomActors,
      avatarById,
      actorVisuals,
      spriteSize,
      spriteGeometries,
      geometryScope,
    ],
  );
  const bubbleLayouts = useMemo(() => {
    return layoutSpeechBubbles(
      roomActors.map((actor) => ({
        id: actor.id,
        body: actorBodies.get(actor.id)!,
        text: speechById.get(actor.id)?.text,
        status: actor.status,
      })),
      mapWidth,
      mapHeight,
      scale,
    );
  }, [roomActors, actorBodies, speechById, mapWidth, mapHeight, scale]);

  useEffect(() => {
    diagnostics.mountedScenes += 1;
    return () => {
      diagnostics.mountedScenes -= 1;
    };
  }, []);

  useLayoutEffect(() => {
    const element = viewport.current;
    if (!element) return;
    const resize = () => {
      const width = element.clientWidth;
      const height = element.clientHeight;
      setViewportSize((current) =>
        current.width === width && current.height === height
          ? current
          : { width, height },
      );
    };
    resize();
    const observer = new ResizeObserver(resize);
    observer.observe(element);
    return () => observer.disconnect();
  }, []);

  useLayoutEffect(() => {
    const element = viewport.current;
    if (!element || element.clientWidth === 0 || element.clientHeight === 0)
      return;
    const previous = previousLayout.current;
    const focus = initialFocus.current;
    const sameMap = previous?.mapId === map.id;
    const anchor = wheelAnchor.current;
    const anchored =
      anchor?.mapId === map.id && Math.abs(anchor.zoom - zoom) < 0.0001;
    // Wheel zoom keeps the pointer's world point fixed; other changes keep the centre.
    const centreX =
      sameMap && previous
        ? (element.scrollLeft + previous.width / 2 - previous.mapLeft) /
          previous.scale
        : focus
          ? (focus.position.x + 0.5) * TILE
          : mapWidth / 2;
    const centreY =
      sameMap && previous
        ? (element.scrollTop + previous.height / 2 - previous.mapTop) /
          previous.scale
        : focus
          ? (focus.position.y + 0.5) * TILE
          : mapHeight / 2;
    element.scrollLeft = Math.max(
      0,
      Math.min(
        surfaceWidth - element.clientWidth,
        mapLeft +
          (anchored ? anchor.worldX : centreX) * scale -
          (anchored ? anchor.x : element.clientWidth / 2),
      ),
    );
    element.scrollTop = Math.max(
      0,
      Math.min(
        surfaceHeight - element.clientHeight,
        mapTop +
          (anchored ? anchor.worldY : centreY) * scale -
          (anchored ? anchor.y : element.clientHeight / 2),
      ),
    );
    if (anchored || anchor?.mapId !== map.id) wheelAnchor.current = null;
    previousLayout.current = {
      mapId: map.id,
      scale,
      mapLeft,
      mapTop,
      width: element.clientWidth,
      height: element.clientHeight,
    };
  }, [
    map.id,
    mapWidth,
    mapHeight,
    zoom,
    scale,
    surfaceWidth,
    surfaceHeight,
    mapLeft,
    mapTop,
    viewportSize.width,
    viewportSize.height,
  ]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: Scope, pause and editor changes explicitly cancel the ref-owned pointer gesture.
  useEffect(() => {
    stopPan();
    tap.current = null;
  }, [map.id, paused, editor.enabled, stopPan]);

  useEffect(() => {
    const element = viewport.current;
    if (!element) return;
    const wheel = (event: WheelEvent) => {
      const current = camera.current;
      if (!current.onZoom || !event.deltaY) return;
      event.preventDefault();
      const amount =
        event.deltaY *
        (event.deltaMode === 1
          ? 16
          : event.deltaMode === 2
            ? element.clientHeight
            : 1);
      const next = Math.max(
        0.75,
        Math.min(
          2,
          Math.round(
            current.zoom *
              Math.exp(-Math.max(-150, Math.min(150, amount)) * 0.001) *
              100,
          ) / 100,
        ),
      );
      if (next === current.zoom) return;
      const mapNode = mapElement.current;
      const viewRect = element.getBoundingClientRect();
      if (!mapNode) return;
      const mapRect = mapNode.getBoundingClientRect();
      stopPan();
      const actualScale = mapRect.width / mapNode.offsetWidth;
      wheelAnchor.current = {
        mapId: current.mapId,
        zoom: next,
        worldX: (event.clientX - mapRect.left) / actualScale,
        worldY: (event.clientY - mapRect.top) / actualScale,
        x: event.clientX - viewRect.left,
        y: event.clientY - viewRect.top,
      };
      camera.current.zoom = next;
      current.onZoom(next);
    };
    element.addEventListener("wheel", wheel, { passive: false });
    return () => element.removeEventListener("wheel", wheel);
  }, [stopPan]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: Map identity must clear a previous map's hover even when the callback is stable.
  useEffect(() => {
    setHover(null);
    props.onHover(null);
  }, [map.id, props.onHover]);

  const cellAtClient = (clientX: number, clientY: number) => {
    const rect = mapElement.current?.getBoundingClientRect();
    if (!rect) return null;
    const point = {
      x: Math.floor(((clientX - rect.left) / rect.width) * map.width),
      y: Math.floor(((clientY - rect.top) / rect.height) * map.height),
    };
    return point.x >= 0 &&
      point.x < map.width &&
      point.y >= 0 &&
      point.y < map.height
      ? point
      : null;
  };
  const commandAt = (
    clientX: number,
    clientY: number,
    target: HTMLElement,
    contextMenu: boolean,
  ) => {
    const point = cellAtClient(clientX, clientY);
    const rect = mapElement.current?.getBoundingClientRect();
    const visualPoint = rect
      ? {
          x: ((clientX - rect.left) / rect.width) * map.width,
          y: ((clientY - rect.top) / rect.height) * map.height,
        }
      : undefined;
    const actorId = target.closest<HTMLElement>("[data-actor]")?.dataset.actor;
    const actor = actorId
      ? actors.find((item) => item.id === actorId && item.mapId === map.id)
      : undefined;
    if (!editor.enabled && contextMenu && actor?.seatId && !actor.moving) {
      const furniture = map.furniture.find((item) => item.id === actor.seatId);
      const definition = furniture && definitions.get(furniture.definitionId);
      const anchor =
        furniture && definition && actor.usePointId
          ? furniturePointGroundPosition(
              furniture,
              definition,
              actor.usePointId,
            )
          : undefined;
      props.onCell(anchor ?? actor.position, true, visualPoint);
      return;
    }
    if (
      !editor.enabled &&
      contextMenu &&
      actor &&
      point?.x === actor.position.x &&
      point.y === actor.position.y &&
      !furnitureAt(world, map, point, "interactive")
    ) {
      props.onActor(actor.id);
      return;
    }
    if (point) props.onCell(point, contextMenu, visualPoint);
  };
  const interact = (event: MouseEvent) => {
    event.preventDefault();
    event.stopPropagation();
    if (pan.current) return;
    mapElement.current?.focus({ preventScroll: true });
    commandAt(event.clientX, event.clientY, event.target as HTMLElement, true);
  };
  const moveHover = (event: MouseEvent) => {
    if (pan.current) return;
    const point = cellAtClient(event.clientX, event.clientY);
    if (point?.x === hover?.x && point?.y === hover?.y) return;
    setHover(point);
    props.onHover(point);
  };
  const startPan = (event: ReactPointerEvent<HTMLDivElement>) => {
    pointerType.current = event.pointerType;
    if (
      scenePointerIntent(editor.enabled, event.button, event.pointerType) !==
        "pan" ||
      pan.current
    )
      return;
    event.preventDefault();
    const element = event.currentTarget;
    pan.current = {
      pointerId: event.pointerId,
      pointerType: event.pointerType,
      mapId: map.id,
      x: event.clientX,
      y: event.clientY,
      left: element.scrollLeft,
      top: element.scrollTop,
      moved: false,
      target: event.target as HTMLElement,
    };
    element.setPointerCapture(event.pointerId);
    setPanning(true);
  };
  const movePan = (event: ReactPointerEvent<HTMLDivElement>) => {
    const start = pan.current;
    if (!start || start.pointerId !== event.pointerId) return;
    event.preventDefault();
    if (Math.hypot(event.clientX - start.x, event.clientY - start.y) > 5)
      start.moved = true;
    event.currentTarget.scrollLeft = start.left - event.clientX + start.x;
    event.currentTarget.scrollTop = start.top - event.clientY + start.y;
  };
  const endPan = (event: ReactPointerEvent<HTMLDivElement>) => {
    const start = pan.current;
    if (start?.pointerId !== event.pointerId) return;
    stopPan();
    if (
      event.type !== "pointerup" ||
      start.pointerType !== "touch" ||
      start.moved ||
      start.mapId !== map.id
    ) {
      tap.current = null;
      return;
    }
    const next = {
      time: performance.now(),
      x: event.clientX,
      y: event.clientY,
    };
    const command = sceneTouchCommand(editor.enabled, tap.current, next);
    if (command !== "pending") {
      tap.current = null;
      commandAt(
        event.clientX,
        event.clientY,
        start.target,
        command === "context",
      );
    } else {
      tap.current = next;
    }
  };
  const handleKeys = (event: KeyboardEvent<HTMLDivElement>) => {
    const target = event.target as HTMLElement;
    if (
      target !== event.currentTarget ||
      target.matches('input,textarea,select,[contenteditable="true"]')
    )
      return;
    const vector: Record<string, Point> = {
      ArrowUp: { x: 0, y: -1 },
      ArrowDown: { x: 0, y: 1 },
      ArrowLeft: { x: -1, y: 0 },
      ArrowRight: { x: 1, y: 0 },
    };
    if (vector[event.key] && (viewer || editor.enabled)) {
      event.preventDefault();
      const step = vector[event.key]!;
      const from = editor.enabled
        ? (cursor ?? selected ?? viewer?.position ?? { x: 0, y: 0 })
        : viewer!.position;
      const next = { x: from.x + step.x, y: from.y + step.y };
      if (
        next.x >= 0 &&
        next.x < map.width &&
        next.y >= 0 &&
        next.y < map.height
      ) {
        if (editor.enabled) {
          setHover(next);
          props.onHover(next);
        } else props.onCell(next);
      }
    } else if (event.key === "Enter") {
      event.preventDefault();
      if (cursor) props.onCell(cursor, !editor.enabled);
    } else if (event.key === "Escape") {
      setHover(null);
      props.onHover(null);
    }
  };

  const selected = map.furniture.find((item) => item.id === editor.selectedId);
  const selectionDefinition =
    selected && definitions.has(selected.definitionId)
      ? orientedDefinition(
          definitions.get(selected.definitionId)!,
          selected.direction,
        )
      : undefined;
  const previewDefinition =
    editor.mode === "place" && definitions.has(editor.definitionId)
      ? orientedDefinition(
          definitions.get(editor.definitionId)!,
          editor.direction,
        )
      : undefined;
  const cellStyle = (point: Point, width = 1, height = 1): CSSProperties => ({
    left: point.x * TILE,
    top: point.y * TILE,
    width: width * TILE,
    height: height * TILE,
  });
  const isOccluding = (
    bounds: { x: number; y: number; width: number; height: number },
    footY: number,
  ) =>
    !editor.enabled &&
    occlusionActors.some((actor) =>
      occludesActor(bounds, footY, actor, spriteSize / TILE),
    );

  return (
    <section
      className={`pixel-scene-world ${map.outdoor ? "pixel-scene-world--outdoor" : ""}`}
    >
      <div
        className={`pixel-scene-world-viewport ${panning ? "pixel-scene-world-viewport--panning" : ""}`}
        ref={viewport}
        data-input-mode={editor.enabled ? "edit" : "play"}
        onPointerDown={startPan}
        onPointerMove={movePan}
        onPointerUp={endPan}
        onPointerCancel={endPan}
        onLostPointerCapture={endPan}
        onClickCapture={(event) => {
          if (!event.detail) return;
          event.preventDefault();
          event.stopPropagation();
          if (
            sceneClickCommand(
              editor.enabled,
              event.button,
              event.detail,
              pointerType.current,
            ) === "primary"
          ) {
            mapElement.current?.focus({ preventScroll: true });
            commandAt(
              event.clientX,
              event.clientY,
              event.target as HTMLElement,
              false,
            );
          }
        }}
        onScroll={() => {
          if (hover) {
            setHover(null);
            props.onHover(null);
          }
        }}
        onAuxClick={(event) => {
          if (event.button === 1) event.preventDefault();
        }}
      >
        <div
          className="pixel-scene-scroll-surface"
          style={{ width: surfaceWidth, height: surfaceHeight }}
        >
          <div
            className={`pixel-scene-world-map ${editor.enabled ? "pixel-scene-world-map--editing" : ""}`}
            ref={mapElement}
            role="application"
            aria-label="房间地图"
            // biome-ignore lint/a11y/noNoninteractiveTabindex: This application surface supports keyboard movement and context commands.
            tabIndex={0}
            style={
              {
                width: mapWidth,
                height: mapHeight,
                left: mapLeft,
                top: mapTop,
                transform: `scale(${scale})`,
                "--pixel-scene-label-scale": 1 / scale,
              } as CSSProperties
            }
            onContextMenu={interact}
            onMouseMove={moveHover}
            onMouseLeave={() => {
              setHover(null);
              props.onHover(null);
            }}
            onKeyDown={handleKeys}
          >
            <Floor map={map} tileImages={world.tileImages} />
            <ShadowLayer
              map={map}
              definitions={definitions}
              settings={world.settings}
              phase={lightingPhase}
            />
            <WallLayer
              map={map}
              actors={occlusionActors}
              definitions={definitions}
              spriteHeightTiles={spriteSize / TILE}
              source={world.tileImages?.wall}
              editor={editor.enabled}
              cellSize={TILE}
            />
            {editor.enabled && (
              <div className="pixel-scene-grid" aria-hidden="true" />
            )}
            {!editor.enabled &&
              props.path.map((point, index) => (
                <span
                  key={`${point.x}:${point.y}`}
                  className={`pixel-scene-path ${index === props.path.length - 1 ? "pixel-scene-path--end" : ""}`}
                  style={cellStyle(point)}
                  aria-hidden="true"
                />
              ))}
            {map.furniture.map((item) => {
              const original = definitionFor(world, item);
              if (!original) return null;
              const definition = orientedDefinition(original, item.direction);
              if (
                (definition.id === "door" || definition.image === "f:door") &&
                map.portals.some(
                  (portal) => portal.x === item.x && portal.y === item.y,
                )
              )
                return null;
              const bounds = visualBounds(item, original);
              const layer = definition.layer ?? "object";
              const depth =
                layer === "wall"
                  ? wallAttachmentDepth(
                      map,
                      {
                        ...item,
                        width: definition.width,
                        height: definition.height,
                      },
                      bounds,
                    )
                  : item.y + definition.height;
              const occupied = roomActors.some((actor) =>
                actorUsesFurniture(actor, item.id),
              );
              const faded =
                layer !== "floor" && !occupied && isOccluding(bounds, depth);
              const style = {
                ...cellStyle(item, definition.width, definition.height),
                zIndex: furnitureDepth(map, item, original),
                "--pixel-scene-sprite-height": `${(definition.renderHeight ?? definition.height) * TILE}px`,
              } as CSSProperties;
              return (
                <div
                  key={item.id}
                  className={`pixel-scene-furniture ${item.id === editor.selectedId ? "pixel-scene-furniture--selected" : ""} ${faded ? "pixel-scene-furniture--occluding" : ""}`}
                  data-furniture={item.id}
                  data-cell={`${item.x},${item.y}`}
                  data-layer={layer}
                  data-occluding={faded}
                  style={style}
                >
                  <span
                    className="pixel-scene-furniture-art"
                    aria-hidden="true"
                  >
                    <FurnitureAnimation
                      item={item}
                      definition={original}
                      enabled={animate}
                      trigger={props.animationTriggers?.[item.id]}
                    />
                    {item.currentContentId && (
                      <span className="pixel-scene-content-marker" />
                    )}
                  </span>
                  {furnitureCells(definition)
                    .filter((cell) => editor.enabled || cell.interactive)
                    .map((cell) => {
                      const point = { x: item.x + cell.x, y: item.y + cell.y };
                      return (
                        <button
                          key={`${cell.x}:${cell.y}`}
                          type="button"
                          className="pixel-scene-furniture-hit"
                          data-hit-cell={`${point.x},${point.y}`}
                          title={definition.name}
                          aria-label={definition.name}
                          style={cellStyle(cell)}
                          onContextMenu={interact}
                          onClick={(event) => {
                            if (!event.detail) {
                              event.stopPropagation();
                              props.onCell(point, !editor.enabled);
                            }
                          }}
                          onKeyDown={(event) => {
                            if (event.key === "Enter" || event.key === " ") {
                              event.preventDefault();
                              event.stopPropagation();
                              props.onCell(point, !editor.enabled);
                            }
                          }}
                        />
                      );
                    })}
                  {editor.enabled && <CellOverlays definition={definition} />}
                  {(original.usePoints ?? []).map((point, index) => {
                    const target = furniturePointWorldPosition(
                      item,
                      original,
                      point.id,
                    );
                    const ground = furniturePointGroundPosition(
                      item,
                      original,
                      point.id,
                    );
                    if (!target || !ground) return null;
                    const pointStyle = {
                      left: (target.x - item.x) * TILE,
                      top: (target.y - item.y) * TILE,
                    };
                    if (editor.enabled)
                      return (
                        <span
                          key={point.id}
                          className="pixel-scene-use-point"
                          data-pixel-scene-use-point={point.id}
                          style={pointStyle}
                          aria-hidden="true"
                        >
                          {index + 1}
                        </span>
                      );
                    if (
                      !original.actions.some((action) =>
                        actionUsePoints(original, action).some(
                          (candidate) => candidate.id === point.id,
                        ),
                      )
                    )
                      return null;
                    return (
                      <button
                        key={point.id}
                        type="button"
                        className="pixel-scene-use-point-hit"
                        data-use-point-hit={point.id}
                        style={pointStyle}
                        aria-label={`${original.name} ${point.label}`}
                        title={`${original.name} ${point.label}`}
                        onContextMenu={(event) => {
                          event.preventDefault();
                          event.stopPropagation();
                          props.onCell(ground, true, target);
                        }}
                        onClick={(event) => {
                          if (!event.detail) {
                            event.stopPropagation();
                            props.onCell(ground, true, target);
                          }
                        }}
                      />
                    );
                  })}
                </div>
              );
            })}
            {map.portals.map((portal) => {
              const sameEntry = (x: number) =>
                map.portals.some(
                  (item) =>
                    item.y === portal.y &&
                    item.x === x &&
                    item.targetMapId === portal.targetMapId &&
                    item.name === portal.name,
                );
              const first = !sameEntry(portal.x - 1);
              let span = 1;
              if (first) while (sameEntry(portal.x + span)) span++;
              return (
                <button
                  type="button"
                  key={portal.id}
                  className="pixel-scene-portal"
                  data-portal={portal.id}
                  data-cell={`${portal.x},${portal.y}`}
                  aria-label={`前往${portal.name}`}
                  title={portal.name}
                  style={cellStyle(portal)}
                  onClick={(event) => {
                    if (!event.detail) {
                      event.stopPropagation();
                      props.onCell(portal, !editor.enabled);
                    }
                  }}
                  onContextMenu={interact}
                >
                  <span
                    className="pixel-scene-portal-art"
                    style={{ zIndex: (portal.y + 1) * 10 + 2 }}
                    aria-hidden="true"
                  >
                    <ArrowUp size={16} strokeWidth={2.5} />
                  </span>
                  {first && (
                    <span
                      className="pixel-scene-portal-name"
                      style={{ left: `${span * 50}%` }}
                    >
                      通往{portal.name}
                    </span>
                  )}
                </button>
              );
            })}
            {roomActors.map((actor) => {
              const avatar = avatarById.get(actor.id);
              if (!avatar) return null;
              const speech = speechById.get(actor.id);
              const size = spriteSize;
              const visual = actorVisuals.get(actor.id)!;
              const body = actorBodies.get(actor.id)!;
              const center = body.x + body.width / 2;
              const visualOffset = {
                x: visual.x - actor.position.x * TILE,
                y: visual.y - actor.position.y * TILE,
              };
              const bubble = bubbleLayouts.get(actor.id);
              const authored = Boolean(
                avatarAnimationClip(
                  avatar,
                  actorActionFor(actor),
                  actor.direction,
                )?.frames.length,
              );
              const outdoors = !indoorCell(
                map,
                Math.floor(actor.position.y) * map.width +
                  Math.floor(actor.position.x),
              );
              const step = activeWalkStep(actor);
              const artDepth = actorArtDepth(actor, map, definitions);
              return (
                <div
                  className={`pixel-scene-person ${step ? "pixel-scene-person--walking" : ""} ${actor.pose ? `pixel-scene-person--${actor.pose}` : ""} ${authored ? "pixel-scene-person--authored" : ""}`}
                  data-actor={actor.id}
                  data-map={map.id}
                  data-appearance-version={avatar.appearanceVersion}
                  data-character-id={avatar.characterId}
                  data-direction={actor.direction}
                  data-pose={actor.pose ?? "standing"}
                  data-seat-id={actor.seatId}
                  data-use-point-id={actor.usePointId}
                  data-using-furniture-id={actor.usingFurnitureId}
                  data-using-action-id={actor.usingActionId}
                  data-cell={`${actor.position.x},${actor.position.y}`}
                  key={`${map.id}:${actor.id}`}
                  style={
                    {
                      ...cellStyle(actor.position),
                      "--walk-step-ms": `${step?.durationMs ?? WALK_STEP_MS}ms`,
                      "--actor-accent": avatar.accent,
                    } as CSSProperties
                  }
                >
                  {lighting.shadows && (!actor.usePointId || actor.moving) && (
                    <span
                      className="pixel-scene-person-shadow"
                      style={{
                        marginLeft: outdoors
                          ? PHASE_STYLE[lightingPhase].dx
                          : 0,
                        marginBottom: outdoors
                          ? -PHASE_STYLE[lightingPhase].dy
                          : 0,
                        zIndex: 2,
                      }}
                      aria-hidden="true"
                    />
                  )}
                  <span
                    className="pixel-scene-person-art"
                    style={{
                      width: size,
                      height: size,
                      zIndex: artDepth,
                      left: visualOffset.x,
                      top: visualOffset.y,
                      bottom: "auto",
                      transform: "none",
                    }}
                    aria-hidden="true"
                  >
                    <ActorAnimation
                      actor={actor}
                      avatar={avatar}
                      size={size}
                      enabled={animate}
                      onSprite={reportActorSprite}
                    />
                  </span>
                  <button
                    type="button"
                    className="pixel-scene-person-sprite"
                    title={
                      avatar.ownerLabel
                        ? `${avatar.name} · ${avatar.ownerLabel}`
                        : avatar.name
                    }
                    aria-label={`${avatar.name}${avatar.ownerLabel ? `，${avatar.ownerLabel}` : ""}${actor.status ? `，${actor.status}` : ""}`}
                    style={{
                      zIndex: artDepth,
                      position: "absolute",
                      left: body.x - actor.position.x * TILE,
                      top: body.y - actor.position.y * TILE,
                      width: body.width,
                      height: body.height,
                    }}
                    onClick={(event) => {
                      if (!event.detail) {
                        event.stopPropagation();
                        if (editor.enabled) props.onCell(actor.position, false);
                        else props.onActor(actor.id);
                      }
                    }}
                    onContextMenu={interact}
                  />
                  <span
                    className={`pixel-scene-person-name ${actor.id === viewerId ? "pixel-scene-person-name--viewer" : ""}`}
                    title={
                      avatar.ownerLabel
                        ? `${avatar.name} · ${avatar.ownerLabel}`
                        : avatar.name
                    }
                    style={{
                      left: center - actor.position.x * TILE,
                      top:
                        body.y +
                        body.height -
                        actor.position.y * TILE +
                        3 / scale,
                    }}
                  >
                    <span>{avatar.name}</span>
                    {avatar.ownerLabel && <small>{avatar.ownerLabel}</small>}
                  </span>
                  {bubble && (
                    <div
                      className="pixel-scene-bubbles"
                      style={
                        {
                          left: bubble.x - actor.position.x * TILE,
                          top: bubble.y - actor.position.y * TILE,
                          width: bubble.width * scale,
                          "--bubble-tail": `${Math.max(6, Math.min(bubble.width * scale - 6, (center - bubble.x) * scale))}px`,
                        } as CSSProperties
                      }
                    >
                      {actor.status && (
                        <span className="pixel-scene-action-bubble">
                          {actor.status}
                        </span>
                      )}
                      {speech && (
                        <span className="pixel-scene-speech-bubble">
                          <span className="pixel-scene-speech-text">
                            {speech.text}
                          </span>
                        </span>
                      )}
                    </div>
                  )}
                </div>
              );
            })}
            <LightLayer
              map={map}
              definitions={definitions}
              settings={world.settings}
              phase={lightingPhase}
            />
            <OutdoorWeatherLayer
              map={map}
              definitions={definitions}
              settings={world.settings}
              phase={lightingPhase}
              paused={paused}
            />
            <WindowLightLayer
              map={map}
              definitions={definitions}
              settings={world.settings}
              phase={lightingPhase}
            />
            {editor.enabled && selected && selectionDefinition && (
              <span
                className="pixel-scene-selection"
                style={cellStyle(
                  selected,
                  selectionDefinition.width,
                  selectionDefinition.height,
                )}
                aria-hidden="true"
              />
            )}
            {cursor && (
              <span
                className={`pixel-scene-cursor pixel-scene-cursor--${editor.enabled ? editor.mode : "walk"}`}
                style={
                  {
                    ...cellStyle(
                      cursor,
                      previewDefinition?.width ?? 1,
                      previewDefinition?.height ?? 1,
                    ),
                    "--pixel-scene-sprite-height": `${(previewDefinition?.renderHeight ?? previewDefinition?.height ?? 1) * TILE}px`,
                  } as CSSProperties
                }
                aria-hidden="true"
              >
                {editor.enabled && previewDefinition && (
                  <SpriteThumb
                    {...furnitureStaticVisual(
                      previewDefinition,
                      editor.direction ?? "down",
                    )}
                  />
                )}
                {editor.enabled && previewDefinition && (
                  <CellOverlays definition={previewDefinition} />
                )}
              </span>
            )}
          </div>
        </div>
      </div>
      <WeatherFrame
        width={viewportSize.width}
        height={viewportSize.height}
        settings={world.settings}
        phase={lightingPhase}
        paused={paused}
        clock={props.clock}
      />
    </section>
  );
}
