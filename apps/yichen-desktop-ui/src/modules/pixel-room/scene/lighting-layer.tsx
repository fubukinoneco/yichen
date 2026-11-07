import { useEffect, useMemo, useRef, useState } from "react";
import {
  activeLightSources,
  bakeLightField,
  effectiveLighting,
  indoorCell,
  lightingSourceKey,
  nextPhaseDelay,
  PHASE_STYLE,
  phaseAt,
  shadowFor,
} from "./lighting.js";
import type { RoomClock } from "./room-clock.js";
import { LOCAL_CLOCK } from "./room-clock.js";
import {
  furnitureShadowPose,
  type ShadowPose,
  shadowSourceKey,
  TIME_SHADOWS,
} from "./shadow-presets.js";
import type {
  FurnitureDefinition,
  LightingPhase,
  RoomMap,
  SceneSettings,
} from "./types.js";

const diagnostics = { lightingDraws: 0, shadowDraws: 0, lightingTimers: 0 };
export function getLightingDiagnostics() {
  return { ...diagnostics };
}
export type { RoomClock } from "./room-clock.js";

export function useLightingPhase(
  settings: SceneSettings,
  paused: boolean,
  clock: RoomClock = LOCAL_CLOCK,
): LightingPhase {
  const config = effectiveLighting(settings);
  const [phase, setPhase] = useState(() => phaseAt(clock.now()));
  useEffect(() => {
    if (config.mode !== "auto" || paused || !(config.enabled || config.shadows))
      return;
    let timer: ReturnType<typeof setTimeout> | undefined;
    function clear() {
      if (timer !== undefined) {
        clearTimeout(timer);
        timer = undefined;
        diagnostics.lightingTimers--;
      }
    }
    function sync() {
      clear();
      if (document.hidden) return;
      const now = clock.now();
      setPhase(phaseAt(now));
      diagnostics.lightingTimers++;
      timer = setTimeout(() => {
        timer = undefined;
        diagnostics.lightingTimers--;
        sync();
      }, nextPhaseDelay(now));
    }
    sync();
    document.addEventListener("visibilitychange", sync);
    return () => {
      clear();
      document.removeEventListener("visibilitychange", sync);
    };
  }, [config.mode, config.enabled, config.shadows, paused, clock]);
  return config.mode === "manual" ? config.phase : phase;
}

export function LightLayer({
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
  const sources = lightingSourceKey(map, definitions);
  const enabled = effectiveLighting(settings).enabled;
  const config = effectiveLighting(settings);
  const weather = config.weather ?? "sunny";
  const padding = (map.wallHeight ?? 3) * 32;
  const pixelPadding = padding / 8;
  // biome-ignore lint/correctness/useExhaustiveDependencies: Bake by geometry and light-source content, not host presence-driven map object identity.
  const field = useMemo(
    () => (enabled ? bakeLightField(map, definitions, phase, weather) : null),
    [
      map.id,
      map.width,
      map.height,
      map.outdoor,
      geometry,
      sources,
      phase,
      enabled,
      weather,
    ],
  );
  useEffect(() => {
    const ctx = canvas.current?.getContext("2d");
    if (!ctx || !field) return;
    ctx.fillStyle = `rgba(15,22,38,${PHASE_STYLE[phase][map.outdoor ? "outdoor" : "indoor"]})`;
    ctx.fillRect(0, 0, field.width, pixelPadding);
    const pixels = ctx.createImageData(field.width, field.height);
    for (let index = 0; index < field.darkness.length; index++) {
      const dark = field.darkness[index]!,
        glow = field.warmth[index]!,
        alpha = dark * (1 - glow) + glow;
      for (let channel = 0; channel < 3; channel++)
        pixels.data[index * 4 + channel] = alpha
          ? Math.round(
              ([15, 22, 38][channel]! * dark * (1 - glow) +
                field.colors[index * 3 + channel]! * glow) /
                alpha,
            )
          : 0;
      pixels.data[index * 4 + 3] = Math.round(alpha * 255);
    }
    ctx.putImageData(pixels, 0, pixelPadding);
    diagnostics.lightingDraws++;
    canvas.current!.dataset.lightDraws = String(diagnostics.lightingDraws);
  }, [field, pixelPadding, phase, map.outdoor]);
  return enabled && field ? (
    <canvas
      className="pixel-scene-light-field"
      ref={canvas}
      width={field.width}
      height={field.height + pixelPadding}
      style={{ top: -padding, height: map.height * 32 + padding }}
      data-light-phase={phase}
      data-light-draws={diagnostics.lightingDraws}
      aria-hidden="true"
      tabIndex={-1}
    />
  ) : null;
}

export function ShadowLayer({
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
  const sources = shadowSourceKey(map, definitions);
  const enabled = effectiveLighting(settings).shadows;
  const weather = effectiveLighting(settings).weather ?? "sunny";
  // biome-ignore lint/correctness/useExhaustiveDependencies: Geometry and source signatures include all tiles, furniture, apertures and shadow definitions used by this static raster.
  useEffect(() => {
    const ctx = canvas.current?.getContext("2d");
    if (!ctx || !enabled) return;
    ctx.clearRect(0, 0, map.width * 32, map.height * 32);
    const lights = activeLightSources(map, definitions, phase, weather);
    const plans: { id: string; dx: number; dy: number; angle: number }[] = [];
    const ellipse = (
      x: number,
      y: number,
      width: number,
      height: number,
      alpha: number,
      pose: ShadowPose,
    ) => {
      ctx.save();
      ctx.translate(x + pose.dx, y + pose.dy);
      ctx.rotate(pose.angle);
      ctx.scale((width / 2) * pose.spread, height / 2);
      const gradient = ctx.createRadialGradient(0, 0, 0, 0, 0, 1);
      gradient.addColorStop(0, `rgba(0,0,0,${alpha * pose.opacity})`);
      gradient.addColorStop(0.55, `rgba(0,0,0,${alpha * pose.opacity * 0.7})`);
      gradient.addColorStop(1, "rgba(0,0,0,0)");
      ctx.fillStyle = gradient;
      ctx.fillRect(-1, -1, 2, 2);
      ctx.restore();
    };
    // Each connected front wall run casts one soft ellipse, rather than overlapping a shadow per tile.
    for (let y = 0; y < map.height; y++) {
      for (let x = 0; x < map.width; ) {
        const front = (xx: number) =>
          map.tiles[y * map.width + xx] === "wall" &&
          (y + 1 === map.height ||
            map.tiles[(y + 1) * map.width + xx] !== "wall");
        if (!front(x)) {
          x++;
          continue;
        }
        const start = x;
        while (x < map.width && front(x)) x++;
        const outsideTile = map.tiles[(y + 1) * map.width + start];
        const outside =
          y + 1 < map.height &&
          outsideTile !== "wood" &&
          outsideTile !== "stone";
        const pose = outside
          ? TIME_SHADOWS[phase]
          : { dx: 0, dy: 1, angle: 0, spread: 1, opacity: 1 };
        ellipse((start + x) * 16, (y + 1) * 32, (x - start) * 32, 12, 0.16, {
          ...pose,
          angle: 0,
        });
      }
    }
    for (const item of map.furniture) {
      const definition = definitions.get(item.definitionId);
      if (
        !definition ||
        (definition.id === "door" &&
          map.portals.some(
            (portal) => portal.x === item.x && portal.y === item.y,
          ))
      )
        continue;
      const shadow = shadowFor(definition, item.direction);
      if (!shadow.enabled) continue;
      const x = item.x + shadow.x + shadow.footprintWidth / 2;
      const y = item.y + shadow.y + shadow.footprintHeight / 2;
      const outside = !indoorCell(
        map,
        Math.floor(y) * map.width + Math.floor(x),
      );
      const pose = furnitureShadowPose(map, x, y, phase, outside, lights);
      ellipse(
        x * 32,
        (item.y + shadow.y + shadow.footprintHeight - 0.1) * 32,
        shadow.width * 32,
        shadow.depth * 32,
        shadow.opacity,
        pose,
      );
      plans.push({ id: item.id, dx: pose.dx, dy: pose.dy, angle: pose.angle });
    }
    diagnostics.shadowDraws++;
    canvas.current!.dataset.shadowDraws = String(diagnostics.shadowDraws);
    canvas.current!.dataset.shadowPlan = JSON.stringify(plans);
  }, [
    map.id,
    map.width,
    map.height,
    map.outdoor,
    geometry,
    sources,
    enabled,
    phase,
    weather,
  ]);
  return enabled ? (
    <canvas
      className="pixel-scene-shadow-field"
      ref={canvas}
      width={map.width * 32}
      height={map.height * 32}
      aria-hidden="true"
      tabIndex={-1}
    />
  ) : null;
}
