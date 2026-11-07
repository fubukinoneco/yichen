import { indoorCell, lightingSourceKey } from "./lighting.js";
import type { FurnitureDefinition, LightingPhase, RoomMap } from "./types.js";

export interface ShadowLight {
  x: number;
  y: number;
  radius: number;
  intensity: number;
}
export interface ShadowPose {
  dx: number;
  dy: number;
  angle: number;
  spread: number;
  opacity: number;
}

export const TIME_SHADOWS: Record<LightingPhase, ShadowPose> = {
  "deep-night": { dx: 0, dy: 1, angle: 0, spread: 1, opacity: 0.85 },
  dawn: { dx: 12, dy: 5, angle: 0.26, spread: 1.25, opacity: 0.9 },
  morning: { dx: 7, dy: 4, angle: 0.18, spread: 1.12, opacity: 1 },
  noon: { dx: 0, dy: 2, angle: 0, spread: 0.92, opacity: 1 },
  afternoon: { dx: -10, dy: 5, angle: -0.24, spread: 1.2, opacity: 1 },
  evening: { dx: -7, dy: 3, angle: -0.18, spread: 1.12, opacity: 0.9 },
};
const CONTACT: ShadowPose = { dx: 0, dy: 1, angle: 0, spread: 1, opacity: 0.9 };

export function shadowSourceKey(
  map: RoomMap,
  definitions: ReadonlyMap<string, FurnitureDefinition>,
): string {
  return JSON.stringify([
    lightingSourceKey(map, definitions),
    map.portals.map((portal) => [portal.x, portal.y]),
    map.furniture.map((item) => {
      const definition = definitions.get(item.definitionId);
      return [
        item.id,
        item.x,
        item.y,
        item.direction,
        definition?.width,
        definition?.height,
        definition?.layer,
        definition?.blocking,
        definition?.cellRules?.map((cell) => [cell.x, cell.y, cell.blocked]),
      ];
    }),
  ]);
}
// Eight pre-authored directions; source coordinates select a preset, never a dynamic projection.
export const LIGHT_SHADOWS: readonly ShadowPose[] = [
  { dx: 8, dy: 0, angle: 0, spread: 1.15, opacity: 1.1 },
  { dx: 7, dy: 4, angle: 0.24, spread: 1.15, opacity: 1.1 },
  { dx: 0, dy: 5, angle: 0, spread: 1.08, opacity: 1.1 },
  { dx: -7, dy: 4, angle: -0.24, spread: 1.15, opacity: 1.1 },
  { dx: -8, dy: 0, angle: 0, spread: 1.15, opacity: 1.1 },
  { dx: -7, dy: -4, angle: 0.24, spread: 1.15, opacity: 1.1 },
  { dx: 0, dy: -5, angle: 0, spread: 1.08, opacity: 1.1 },
  { dx: 7, dy: -4, angle: -0.24, spread: 1.15, opacity: 1.1 },
];

function clearLightPath(
  map: RoomMap,
  x: number,
  y: number,
  light: ShadowLight,
): boolean {
  const domain = indoorCell(map, Math.floor(y) * map.width + Math.floor(x));
  const steps = Math.ceil(
    Math.max(Math.abs(light.x - x), Math.abs(light.y - y)) * 4,
  );
  for (let i = 0; i <= steps; i++) {
    const t = steps ? i / steps : 0;
    const cx = Math.floor(x + (light.x - x) * t),
      cy = Math.floor(y + (light.y - y) * t);
    if (cx < 0 || cy < 0 || cx >= map.width || cy >= map.height) return false;
    const index = cy * map.width + cx;
    if (map.tiles[index] === "wall" || indoorCell(map, index) !== domain)
      return false;
  }
  return true;
}

/** Called only when the cached furniture shadow canvas is invalidated. */
export function furnitureShadowPose(
  map: RoomMap,
  x: number,
  y: number,
  phase: LightingPhase,
  outdoor: boolean,
  lights: readonly ShadowLight[],
): ShadowPose {
  if (outdoor && phase !== "deep-night") return TIME_SHADOWS[phase];
  let nearest: ShadowLight | undefined,
    best = Infinity;
  for (const light of lights) {
    const distance = Math.hypot(x - light.x, y - light.y);
    if (
      light.intensity <= 0 ||
      distance < 0.05 ||
      distance > light.radius ||
      distance >= best ||
      !clearLightPath(map, x, y, light)
    )
      continue;
    nearest = light;
    best = distance;
  }
  if (!nearest) return outdoor ? TIME_SHADOWS[phase] : CONTACT;
  const octant =
    (Math.round(Math.atan2(y - nearest.y, x - nearest.x) / (Math.PI / 4)) + 8) %
    8;
  return LIGHT_SHADOWS[octant]!;
}
