import { useEffect, useMemo, useRef } from "react";
import { clipFrames } from "./animation.js";
import type { ArtRect } from "./art-pack.js";
import {
  officialWindowApertures,
  parseArtAssetReference,
  WINDOW_SPRITE_SIZES,
} from "./art-pack.js";
import type { WallCell } from "./autotile.js";
import { effectiveFurnitureDefinition } from "./furniture-actions.js";
import { furnitureStaticVisual } from "./furniture-visual.js";
import {
  activeLightSources,
  effectiveLighting,
  indoorCell,
} from "./lighting.js";
import { defaultFurnitureLight } from "./lighting-config.js";
import { orientedDefinition, visualBounds } from "./spatial.js";
import type {
  Direction,
  Furniture,
  FurnitureDefinition,
  LightingPhase,
  Point,
  RoomMap,
  SceneSettings,
  WeatherKind,
} from "./types.js";

const TILE = 32;
const diagnostics = { windowLightDraws: 0, windowLightBeams: 0 };
export function getWindowLightDiagnostics() {
  return { ...diagnostics };
}

export const WINDOW_SUN_STYLE: Readonly<
  Record<LightingPhase, { length: number; drift: number }>
> = {
  "deep-night": { length: 0, drift: 0 },
  dawn: { length: 5.5, drift: 1.7 },
  morning: { length: 4.4, drift: 1.15 },
  noon: { length: 2.8, drift: 0.05 },
  afternoon: { length: 4.8, drift: -1.4 },
  evening: { length: 6.2, drift: -2.3 },
};

function activeWindowImage(
  item: Furniture,
  definition: FurnitureDefinition,
): string {
  definition = effectiveFurnitureDefinition(item, definition);
  const direction = item.direction ?? "down";
  const clip = definition.actions.find(
    (action) => action.id === item.stateActionId,
  )?.animation;
  return (
    clipFrames(clip, direction)[0] ??
    furnitureStaticVisual(definition, direction).image
  );
}

export function windowApertureSourceKey(
  map: RoomMap,
  definitions: ReadonlyMap<string, FurnitureDefinition>,
): string {
  return JSON.stringify(
    map.furniture.flatMap((item) => {
      const definition = definitions.get(item.definitionId);
      if (definition?.layer !== "wall") return [];
      const image = activeWindowImage(item, definition);
      return officialWindowApertures(image)?.length
        ? [
            [
              item.x,
              item.y,
              item.direction,
              definition.width,
              definition.height,
              definition.renderHeight,
              image,
            ],
          ]
        : [];
    }),
  );
}

/** The alpha-cropped sprite is contained in its visual box and anchored to the bottom. */
export function windowApertureRects(
  item: Furniture,
  definition: FurnitureDefinition,
): ArtRect[] {
  if (definition.layer !== "wall") return [];
  const image = activeWindowImage(item, definition);
  const panes = officialWindowApertures(image);
  if (!panes?.length) return [];
  const direction = parseArtAssetReference(image)?.direction ?? "down";
  const [width, height] = WINDOW_SPRITE_SIZES[direction];
  const box = visualBounds(item, definition);
  const scale = Math.min(box.width / width, box.height / height);
  const left = box.x + (box.width - width * scale) / 2;
  const top = box.y + box.height - height * scale;
  return panes.map((pane) => ({
    x: left + pane.x * width * scale,
    y: top + pane.y * height * scale,
    width: pane.width * width * scale,
    height: pane.height * height * scale,
  }));
}

export function mapWindowApertures(
  map: RoomMap,
  definitions: ReadonlyMap<string, FurnitureDefinition>,
): ArtRect[] {
  return map.furniture.flatMap((item) => {
    const definition = definitions.get(item.definitionId);
    return definition ? windowApertureRects(item, definition) : [];
  });
}

function intersectRect(a: ArtRect, b: ArtRect): ArtRect | null {
  const x = Math.max(a.x, b.x),
    y = Math.max(a.y, b.y);
  const width = Math.min(a.x + a.width, b.x + b.width) - x;
  const height = Math.min(a.y + a.height, b.y + b.height) - y;
  return width > 0 && height > 0 ? { x, y, width, height } : null;
}

// Disjoint strips keep overlapping apertures a union rather than even-odd XOR holes.
function disjointRects(rects: ArtRect[]): ArtRect[] {
  const edges = [
    ...new Set(rects.flatMap((rect) => [rect.y, rect.y + rect.height])),
  ].sort((a, b) => a - b);
  const result: ArtRect[] = [];
  for (let row = 0; row + 1 < edges.length; row++) {
    const y = edges[row]!,
      bottom = edges[row + 1]!;
    const intervals = rects
      .filter((rect) => rect.y < bottom && rect.y + rect.height > y)
      .map((rect) => [rect.x, rect.x + rect.width] as const)
      .sort((a, b) => a[0] - b[0]);
    let left: number | undefined,
      right = 0;
    for (const interval of intervals) {
      if (left !== undefined && interval[0] > right) {
        result.push({ x: left, y, width: right - left, height: bottom - y });
        left = undefined;
      }
      if (left === undefined) left = interval[0];
      right = Math.max(right, interval[1]);
    }
    if (left !== undefined)
      result.push({ x: left, y, width: right - left, height: bottom - y });
  }
  return result;
}

export function wallApertureClip(
  cell: WallCell,
  apertures: readonly ArtRect[],
  cellSize = TILE,
): string | undefined {
  if (!cell.faceHeight) return undefined;
  const face = {
    x: cell.x,
    y: cell.renderY + 1,
    width: 1,
    height: cell.faceHeight,
  };
  const holes = disjointRects(
    apertures.flatMap((rect) => {
      const part = intersectRect(face, rect);
      return part ? [part] : [];
    }),
  );
  if (!holes.length) return undefined;
  const number = (value: number) => Math.round(value * cellSize * 1000) / 1000;
  const pathRect = (x: number, y: number, width: number, height: number) =>
    `M${number(x)} ${number(y)}h${number(width)}v${number(height)}h${number(-width)}Z`;
  const paths = [
    pathRect(0, 0, 1, cell.renderHeight),
    ...holes.map((rect) =>
      pathRect(rect.x - cell.x, rect.y - cell.renderY, rect.width, rect.height),
    ),
  ];
  return `path(evenodd, "${paths.join("")}")`;
}

export interface WindowLightPlan {
  id: string;
  origin: Point;
  end: Point;
  side: Point;
  nearWidth: number;
  farWidth: number;
  color: string;
  strength: number;
  cells: number[];
}

function smoothstep(start: number, end: number, value: number): number {
  const t = Math.max(0, Math.min(1, (value - start) / (end - start)));
  return t * t * (3 - 2 * t);
}

function sunlightProfile(plan: WindowLightPlan) {
  const dx = plan.end.x - plan.origin.x,
    dy = plan.end.y - plan.origin.y;
  const forward = { x: -plan.side.y, y: plan.side.x };
  const length = dx * forward.x + dy * forward.y;
  const drift = dx * plan.side.x + dy * plan.side.y;
  return (x: number, y: number): number => {
    if (length <= 0) return 0;
    const px = x - plan.origin.x,
      py = y - plan.origin.y;
    const along = (px * forward.x + py * forward.y) / length;
    if (along <= 0 || along >= 1.12) return 0;
    const width = plan.nearWidth + (plan.farWidth - plan.nearWidth) * along;
    const cross =
      (px * plan.side.x + py * plan.side.y - drift * along) / (width / 2);
    const edge = 1 - smoothstep(0.4, 1.3, Math.abs(cross));
    const distance =
      smoothstep(0, 0.13, along) * (1 - smoothstep(0.42, 1.12, along));
    // A projected pane pair remains legible, with softened mullions rather than a flat color wash.
    const mullion =
      1 -
      Math.exp(-((cross / 0.12) ** 2)) * 0.42 -
      Math.exp(-(((along - 0.34) / 0.042) ** 2)) * 0.25;
    const pane =
      0.76 + 0.24 * Math.exp(-(((Math.abs(cross) - 0.46) / 0.24) ** 2));
    return (
      plan.strength * 0.92 * edge * distance * Math.max(0.2, mullion) * pane
    );
  };
}

export function windowSunlightOpacity(
  plan: WindowLightPlan,
  point: Point,
): number {
  return sunlightProfile(plan)(point.x, point.y);
}

export function windowLightBounds(plan: WindowLightPlan): ArtRect {
  const dx = plan.end.x - plan.origin.x,
    dy = plan.end.y - plan.origin.y;
  const corners = [0, 1.12].flatMap((along) =>
    [-1, 1].map((side) => {
      const width = plan.nearWidth + (plan.farWidth - plan.nearWidth) * along;
      return {
        x: plan.origin.x + dx * along + plan.side.x * width * 0.65 * side,
        y: plan.origin.y + dy * along + plan.side.y * width * 0.65 * side,
      };
    }),
  );
  const x = Math.min(...corners.map((point) => point.x)),
    y = Math.min(...corners.map((point) => point.y));
  return {
    x,
    y,
    width: Math.max(...corners.map((point) => point.x)) - x,
    height: Math.max(...corners.map((point) => point.y)) - y,
  };
}

export function windowLightSourceKey(
  map: RoomMap,
  definitions: ReadonlyMap<string, FurnitureDefinition>,
): string {
  return JSON.stringify(
    map.furniture.flatMap((item) => {
      const definition = definitions.get(item.definitionId);
      if (!definition) return [];
      const light = definition.light ?? defaultFurnitureLight(definition);
      return light?.kind === "window"
        ? [
            [
              item.id,
              item.x,
              item.y,
              item.direction,
              item.stateActionId,
              definition.width,
              definition.height,
              definition.defaultAnimationActionId,
              light,
            ],
          ]
        : [];
    }),
  );
}

function indoorFloor(map: RoomMap, x: number, y: number): boolean {
  return (
    x >= 0 &&
    y >= 0 &&
    x < map.width &&
    y < map.height &&
    map.tiles[y * map.width + x] !== "wall" &&
    indoorCell(map, y * map.width + x)
  );
}

/** A bounded cell-level visibility check is baked once; a beam cannot wrap around a wall. */
export function windowFloorVisible(
  map: RoomMap,
  start: Point,
  end: Point,
): boolean {
  let x = start.x,
    y = start.y;
  if (!indoorFloor(map, x, y) || !indoorFloor(map, end.x, end.y)) return false;
  const dx = end.x - x,
    dy = end.y - y;
  const stepX = Math.sign(dx),
    stepY = Math.sign(dy);
  const deltaX = dx ? 1 / Math.abs(dx) : Infinity,
    deltaY = dy ? 1 / Math.abs(dy) : Infinity;
  let nextX = deltaX / 2,
    nextY = deltaY / 2;
  while (x !== end.x || y !== end.y) {
    if (Math.abs(nextX - nextY) < 1e-9) {
      if (!indoorFloor(map, x + stepX, y) || !indoorFloor(map, x, y + stepY))
        return false;
      x += stepX;
      y += stepY;
      nextX += deltaX;
      nextY += deltaY;
    } else if (nextX < nextY) {
      x += stepX;
      nextX += deltaX;
    } else {
      y += stepY;
      nextY += deltaY;
    }
    if (!indoorFloor(map, x, y)) return false;
  }
  return true;
}

const FORWARD: Readonly<Record<Direction, Point>> = {
  down: { x: 0, y: 1 },
  left: { x: -1, y: 0 },
  up: { x: 0, y: -1 },
  right: { x: 1, y: 0 },
};

export function buildWindowLightPlans(
  map: RoomMap,
  definitions: ReadonlyMap<string, FurnitureDefinition>,
  phase: LightingPhase,
  weather: WeatherKind = "sunny",
): WindowLightPlan[] {
  const style = WINDOW_SUN_STYLE[phase];
  if (!style.length || (weather !== "sunny" && weather !== "partly-cloudy"))
    return [];
  const plans: WindowLightPlan[] = [];
  const sources = new Map(
    activeLightSources(map, definitions, phase, weather).map((source) => [
      source.id,
      source,
    ]),
  );
  for (const item of map.furniture) {
    const definition = definitions.get(item.definitionId);
    if (!definition) continue;
    const light = definition.light ?? defaultFurnitureLight(definition);
    const source = sources.get(item.id);
    if (!light || source?.kind !== "window") continue;
    const strength = source.intensity * 0.95;
    const direction = item.direction ?? "down",
      forward = FORWARD[direction];
    const layout = orientedDefinition(definition, direction),
      side = { x: forward.y, y: -forward.x };
    const origin = {
      x: source.x - forward.x * 0.5,
      y: source.y - forward.y * 0.5,
    };
    const seed = { x: Math.floor(source.x), y: Math.floor(source.y) };
    const radiusScale = light.radius / 5;
    const end = {
      x:
        origin.x +
        (forward.x * style.length + side.x * style.drift) * radiusScale,
      y:
        origin.y +
        (forward.y * style.length + side.y * style.drift) * radiusScale,
    };
    const nearWidth =
      (direction === "down" || direction === "up"
        ? layout.width
        : layout.height) * 0.53;
    const farWidth = nearWidth * 1.7;
    const color =
      light.color === "#fff5d7"
        ? phase === "dawn" || phase === "evening"
          ? "#ffd9a0"
          : phase === "afternoon"
            ? "#ffe3ad"
            : "#fff0cf"
        : light.color;
    const plan: WindowLightPlan = {
      id: item.id,
      origin,
      end,
      side,
      nearWidth,
      farWidth,
      color,
      strength,
      cells: [],
    };
    const bounds = windowLightBounds(plan);
    const left = Math.max(0, Math.floor(bounds.x)),
      top = Math.max(0, Math.floor(bounds.y));
    const right = Math.min(map.width - 1, Math.ceil(bounds.x + bounds.width));
    const bottom = Math.min(
      map.height - 1,
      Math.ceil(bounds.y + bounds.height),
    );
    for (let y = top; y <= bottom; y++)
      for (let x = left; x <= right; x++) {
        if (windowFloorVisible(map, seed, { x, y }))
          plan.cells.push(y * map.width + x);
      }
    if (plan.cells.length) plans.push(plan);
  }
  return plans;
}

export function paintWindowLight(
  c: CanvasRenderingContext2D,
  plans: readonly WindowLightPlan[],
  mapWidth: number,
  mapHeight: number,
) {
  c.clearRect(0, 0, mapWidth * TILE, mapHeight * TILE);
  if (!plans.length) return;
  const raster = c.canvas.ownerDocument.createElement("canvas");
  const surface = raster.getContext("2d");
  if (!surface) return;
  for (const plan of plans) {
    const bounds = windowLightBounds(plan);
    const left = Math.max(0, Math.floor((bounds.x * TILE) / 2) * 2);
    const top = Math.max(0, Math.floor((bounds.y * TILE) / 2) * 2);
    const right = Math.min(
      mapWidth * TILE,
      Math.ceil(((bounds.x + bounds.width) * TILE) / 2) * 2,
    );
    const bottom = Math.min(
      mapHeight * TILE,
      Math.ceil(((bounds.y + bounds.height) * TILE) / 2) * 2,
    );
    if (right <= left || bottom <= top) continue;
    raster.width = (right - left) / 2;
    raster.height = (bottom - top) / 2;
    const pixels = surface.createImageData(raster.width, raster.height);
    const rgb = [1, 3, 5].map((offset) =>
      Number.parseInt(plan.color.slice(offset, offset + 2), 16),
    );
    const opacity = sunlightProfile(plan);
    for (let y = 0; y < raster.height; y++)
      for (let x = 0; x < raster.width; x++) {
        const index = (y * raster.width + x) * 4;
        const alpha = opacity(
          (left + x * 2 + 1) / TILE,
          (top + y * 2 + 1) / TILE,
        );
        pixels.data[index] = rgb[0]!;
        pixels.data[index + 1] = rgb[1]!;
        pixels.data[index + 2] = rgb[2]!;
        pixels.data[index + 3] = Math.round(alpha * 255);
      }
    surface.putImageData(pixels, 0, 0);
    c.save();
    c.beginPath();
    for (const cell of plan.cells)
      c.rect(
        (cell % mapWidth) * TILE,
        Math.floor(cell / mapWidth) * TILE,
        TILE,
        TILE,
      );
    c.clip();
    c.imageSmoothingEnabled = true;
    c.drawImage(raster, left, top, right - left, bottom - top);
    c.restore();
  }
}

export function WindowLightLayer({
  map,
  definitions,
  settings,
  phase,
}: {
  map: RoomMap;
  definitions: ReadonlyMap<string, FurnitureDefinition>;
  settings: SceneSettings;
  phase: LightingPhase;
}) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const geometry = useMemo(() => map.tiles.join(","), [map.tiles]);
  const sources = windowLightSourceKey(map, definitions);
  const config = effectiveLighting(settings);
  const weather = config.weather ?? "sunny";
  // biome-ignore lint/correctness/useExhaustiveDependencies: Geometry and window source content fully determine static beams; presence must not rebake them.
  const plans = useMemo(
    () =>
      config.enabled
        ? buildWindowLightPlans(map, definitions, phase, weather)
        : [],
    [
      map.id,
      map.width,
      map.height,
      map.outdoor,
      geometry,
      sources,
      phase,
      weather,
      config.enabled,
    ],
  );
  useEffect(() => {
    diagnostics.windowLightBeams = plans.length;
    const c = canvas.current?.getContext("2d");
    if (!c) return;
    paintWindowLight(c, plans, map.width, map.height);
    diagnostics.windowLightDraws++;
    canvas.current!.dataset.windowLightDraws = String(
      diagnostics.windowLightDraws,
    );
  }, [plans, map.width, map.height]);
  return config.enabled ? (
    <canvas
      ref={canvas}
      className="pixel-scene-window-light"
      width={map.width * TILE}
      height={map.height * TILE}
      style={{
        position: "absolute",
        left: 0,
        top: 0,
        width: "100%",
        height: "100%",
        pointerEvents: "none",
        zIndex: 3001,
      }}
      data-window-light-phase={phase}
      data-window-light-weather={weather}
      data-window-beams={plans.length}
      data-window-light-draws={diagnostics.windowLightDraws}
      aria-hidden="true"
      tabIndex={-1}
    />
  ) : null;
}
