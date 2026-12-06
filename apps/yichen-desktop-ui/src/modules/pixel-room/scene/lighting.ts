import {
  defaultFurnitureLight,
  defaultFurnitureShadow,
  defaultLightingSettings,
  LIGHTING_PHASE_START_HOURS,
  WEATHER_STYLES,
} from "./lighting-config.js";
import { furnitureCells, orientedDefinition } from "./spatial.js";
import {
  type FurnitureDefinition,
  type FurnitureLight,
  LIGHTING_PHASES,
  type LightingPhase,
  type Point,
  type RoomMap,
  type SceneSettings,
  type WeatherKind,
} from "./types.js";

export const LIGHT_CELL = 4;
export const PHASE_STYLE: Record<
  LightingPhase,
  {
    outdoor: number;
    indoor: number;
    sun: number;
    dx: number;
    dy: number;
    spread: number;
  }
> = {
  "deep-night": {
    outdoor: 0.56,
    indoor: 0.36,
    sun: 0,
    dx: 0,
    dy: 0,
    spread: 1,
  },
  dawn: { outdoor: 0.27, indoor: 0.25, sun: 0.3, dx: 5, dy: 2, spread: 1.25 },
  morning: {
    outdoor: 0.05,
    indoor: 0.16,
    sun: 0.72,
    dx: 3,
    dy: 2,
    spread: 1.12,
  },
  noon: { outdoor: 0.01, indoor: 0.12, sun: 0.95, dx: 0, dy: 1, spread: 0.9 },
  afternoon: {
    outdoor: 0.07,
    indoor: 0.18,
    sun: 0.64,
    dx: -4,
    dy: 2,
    spread: 1.18,
  },
  evening: { outdoor: 0.4, indoor: 0.3, sun: 0.1, dx: -2, dy: 1, spread: 1.1 },
};

export function phaseAt(date: Date): LightingPhase {
  const hour = date.getHours();
  for (let i = LIGHTING_PHASES.length - 1; i >= 0; i--)
    if (hour >= LIGHTING_PHASE_START_HOURS[i]!) return LIGHTING_PHASES[i]!;
  return "deep-night";
}

export function nextPhaseDelay(date: Date): number {
  const next = new Date(date);
  const hour = LIGHTING_PHASE_START_HOURS.find(
    (value) => value > date.getHours(),
  );
  if (hour === undefined) {
    next.setDate(next.getDate() + 1);
    next.setHours(0, 0, 0, 0);
  } else next.setHours(hour, 0, 0, 0);
  return Math.max(1, next.getTime() - date.getTime());
}

export function indoorCell(map: RoomMap, index: number): boolean {
  const tile = map.tiles[index];
  return (
    tile === "wood" ||
    (tile === "wall" && !map.outdoor) ||
    (tile === "stone" && !map.outdoor)
  );
}

export function shadowFor(
  definition: FurnitureDefinition,
  direction: import("./types.js").Direction = "down",
) {
  const oriented = orientedDefinition(definition, direction);
  const cells = furnitureCells(oriented);
  const occupied = cells.filter((cell) => cell.blocked);
  const footprint = occupied.length ? occupied : cells;
  const minX = Math.min(...footprint.map((cell) => cell.x)),
    minY = Math.min(...footprint.map((cell) => cell.y));
  const width = Math.max(...footprint.map((cell) => cell.x)) - minX + 1;
  const height = Math.max(...footprint.map((cell) => cell.y)) - minY + 1;
  return {
    ...defaultFurnitureShadow({ ...oriented, width, height }),
    x: minX,
    y: minY,
    footprintWidth: width,
    footprintHeight: height,
  };
}

export function lightingSourceKey(
  map: RoomMap,
  definitions: ReadonlyMap<string, FurnitureDefinition>,
): string {
  return JSON.stringify(
    map.furniture.flatMap((item) => {
      const definition = definitions.get(item.definitionId);
      if (!definition) return [];
      const light = definition.light ?? defaultFurnitureLight(definition);
      if (!light) return [];
      return [
        [
          item.id,
          item.x,
          item.y,
          item.direction,
          light.activeActionIds ? item.stateActionId : undefined,
          definition.width,
          definition.height,
          definition.defaultAnimationActionId,
          light,
        ],
      ];
    }),
  );
}

export function furnitureLightCell(
  definition: FurnitureDefinition,
  light = definition.light ?? defaultFurnitureLight(definition),
): Point {
  return light?.cell
    ? { ...light.cell }
    : {
        x: Math.floor(definition.width / 2),
        y: Math.floor(definition.height / 2),
      };
}

export interface ActiveLightSource extends Point {
  id: string;
  kind: FurnitureLight["kind"];
  color: string;
  radius: number;
  intensity: number;
  domain: "indoor" | "outdoor";
}

/** Resolve one authored footprint cell before static lights and shadows share its position. */
export function activeLightSources(
  map: RoomMap,
  definitions: ReadonlyMap<string, FurnitureDefinition>,
  phase: LightingPhase,
  weather: WeatherKind = "sunny",
): ActiveLightSource[] {
  const sources: ActiveLightSource[] = [];
  for (const item of map.furniture) {
    const definition = definitions.get(item.definitionId);
    if (!definition) continue;
    const light = definition.light ?? defaultFurnitureLight(definition);
    if (!light?.enabled || !light.intensity) continue;
    const state = item.stateActionId ?? definition.defaultAnimationActionId;
    if (
      light.activeActionIds &&
      (!state || !light.activeActionIds.includes(state))
    )
      continue;
    const window = light.kind === "window";
    const intensity =
      light.intensity *
      (window ? PHASE_STYLE[phase].sun * WEATHER_STYLES[weather].sunlight : 1);
    if (!intensity) continue;
    const direction = item.direction ?? "down";
    const cell = furnitureLightCell(definition, light);
    const { width, height } = definition;
    const rotated =
      direction === "down"
        ? cell
        : direction === "up"
          ? { x: width - 1 - cell.x, y: height - 1 - cell.y }
          : direction === "left"
            ? { x: height - 1 - cell.y, y: cell.x }
            : { x: cell.y, y: width - 1 - cell.x };
    let x = item.x + rotated.x,
      y = item.y + rotated.y;
    if (window) {
      if (direction === "down") y = item.y + height;
      else if (direction === "up") y = item.y - 1;
      else if (direction === "left") x = item.x - 1;
      else x = item.x + height;
    }
    if (
      x < 0 ||
      y < 0 ||
      x >= map.width ||
      y >= map.height ||
      map.tiles[y * map.width + x] === "wall"
    )
      continue;
    const indoor = indoorCell(map, y * map.width + x);
    if (window && !indoor) continue;
    sources.push({
      id: item.id,
      x: x + 0.5,
      y: y + 0.5,
      kind: light.kind,
      color: light.color,
      radius: light.radius,
      intensity,
      domain: indoor ? "indoor" : "outdoor",
    });
  }
  return sources;
}

export interface LightField {
  width: number;
  height: number;
  darkness: Float32Array;
  warmth: Float32Array;
  colors: Uint8Array;
}

/** Bake a small light map on changes only. Walls and indoor/outdoor boundaries stop propagation. */
export function bakeLightField(
  map: RoomMap,
  definitions: ReadonlyMap<string, FurnitureDefinition>,
  phase: LightingPhase,
  weather: WeatherKind = "sunny",
): LightField {
  const width = map.width * LIGHT_CELL,
    height = map.height * LIGHT_CELL;
  const darkness = new Float32Array(width * height),
    warmth = new Float32Array(width * height),
    colors = new Uint8Array(width * height * 3);
  const style = PHASE_STYLE[phase];
  const sky = WEATHER_STYLES[weather];
  for (let y = 0; y < height; y++)
    for (let x = 0; x < width; x++) {
      const cell =
        Math.floor(y / LIGHT_CELL) * map.width + Math.floor(x / LIGHT_CELL);
      darkness[y * width + x] = Math.min(
        0.75,
        indoorCell(map, cell)
          ? style.indoor + sky.ambientDarkness * 0.35
          : style.outdoor + sky.ambientDarkness,
      );
    }
  const inside = (x: number, y: number) =>
    x >= 0 && y >= 0 && x < map.width && y < map.height;
  for (const source of activeLightSources(map, definitions, phase, weather)) {
    const window = source.kind === "window";
    const domain = source.domain === "indoor";
    const cx = source.x,
      cy = source.y,
      radius = source.radius;
    const sx = Math.floor(cx),
      sy = Math.floor(cy);
    const rgb = [1, 3, 5].map((offset) =>
      Number.parseInt(source.color.slice(offset, offset + 2), 16),
    );
    const distances = new Map<number, number>();
    const start = sy * map.width + sx;
    const queue = [start];
    distances.set(start, 0);
    for (let head = 0; head < queue.length; head++) {
      const cell = queue[head]!,
        x = cell % map.width,
        y = Math.floor(cell / map.width),
        distance = distances.get(cell)!;
      if (distance + 1 > radius) continue;
      for (const [dx, dy] of [
        [1, 0],
        [-1, 0],
        [0, 1],
        [0, -1],
      ] as const) {
        const nx = x + dx,
          ny = y + dy,
          next = ny * map.width + nx;
        if (
          !inside(nx, ny) ||
          distances.has(next) ||
          map.tiles[next] === "wall" ||
          indoorCell(map, next) !== domain
        )
          continue;
        distances.set(next, distance + 1);
        queue.push(next);
      }
    }
    for (const cell of queue) {
      const tx = cell % map.width,
        ty = Math.floor(cell / map.width),
        route = distances.get(cell)!;
      for (let py = 0; py < LIGHT_CELL; py++)
        for (let px = 0; px < LIGHT_CELL; px++) {
          const distance = Math.max(
            Math.hypot(
              tx + (px + 0.5) / LIGHT_CELL - cx,
              ty + (py + 0.5) / LIGHT_CELL - cy,
            ),
            route * 0.72,
          );
          const fade = Math.max(0, 1 - distance / radius);
          const value = source.intensity * fade * fade * (3 - 2 * fade);
          const index = (ty * LIGHT_CELL + py) * width + tx * LIGHT_CELL + px;
          darkness[index] = darkness[index]! * (1 - value * 0.96);
          const glow = value * (window ? 0.035 : 0.14);
          if (glow > warmth[index]!) {
            warmth[index] = glow;
            for (let channel = 0; channel < 3; channel++)
              colors[index * 3 + channel] = rgb[channel]!;
          }
        }
    }
  }
  return { width, height, darkness, warmth, colors };
}

export function effectiveLighting(settings: SceneSettings) {
  return settings.lighting ?? defaultLightingSettings();
}
