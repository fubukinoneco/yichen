import { Clock3, Cloud, CloudRain, CloudSnow, Sun } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { useClipFrame } from "./animation-hooks.js";
import { effectiveLighting } from "./lighting.js";
import { LIGHTING_PHASE_LABELS, WEATHER_STYLES } from "./lighting-config.js";
import type { RoomClock } from "./room-clock.js";
import { LOCAL_CLOCK } from "./room-clock.js";
import type {
  FurnitureDefinition,
  LightingPhase,
  RoomMap,
  SceneSettings,
  WeatherKind,
} from "./types.js";
import {
  cloudWeather,
  outdoorCellIndexes,
  outsideMask,
  PRECIPITATION_MAP_RESOLUTION,
  paintCloudShadow,
  paintPrecipitation,
  paintWeatherEdge,
  precipitation,
  WEATHER_FRAMES,
  WEATHER_LOOP,
  WEATHER_MAP_RESOLUTION,
  WEATHER_SWAY,
  weatherCanvasSize,
} from "./weather.js";
import { windowApertureSourceKey } from "./window-light.js";

const diagnostics = {
  weatherBuilds: 0,
  weatherDraws: 0,
  cloudBuilds: 0,
  cloudDraws: 0,
  precipitationBuilds: 0,
  precipitationDraws: 0,
  weatherClockTimers: 0,
};
export function getWeatherDiagnostics() {
  return { ...diagnostics };
}
const TIME = new Intl.DateTimeFormat("zh-CN", {
  hour: "2-digit",
  minute: "2-digit",
  hour12: false,
});

function WeatherCaption({
  weather,
  settings,
  phase,
  paused,
  clock,
}: {
  weather: WeatherKind;
  settings: SceneSettings;
  phase: LightingPhase;
  paused: boolean;
  clock: RoomClock;
}) {
  const [time, setTime] = useState(() => TIME.format(clock.now()));
  useEffect(() => {
    if (paused) return;
    let timer: ReturnType<typeof setTimeout> | undefined;
    function clear() {
      if (timer !== undefined) {
        clearTimeout(timer);
        timer = undefined;
        diagnostics.weatherClockTimers--;
      }
    }
    function refresh() {
      clear();
      if (document.hidden) return;
      const now = clock.now();
      setTime(TIME.format(now));
      diagnostics.weatherClockTimers++;
      timer = setTimeout(
        () => {
          timer = undefined;
          diagnostics.weatherClockTimers--;
          refresh();
        },
        60_000 - (now.getTime() % 60_000),
      );
    }
    refresh();
    document.addEventListener("visibilitychange", refresh);
    return () => {
      clear();
      document.removeEventListener("visibilitychange", refresh);
    };
  }, [paused, clock]);
  const kind = precipitation(weather),
    Icon =
      kind === "rain"
        ? CloudRain
        : kind === "snow"
          ? CloudSnow
          : weather === "sunny"
            ? Sun
            : Cloud;
  return (
    <div className="pixel-scene-weather-caption" data-weather-caption={weather}>
      <span>
        <Clock3 size={13} />
        <time>{time}</time>
        <span className="pixel-scene-clock-source">
          {clock.label ?? (clock === LOCAL_CLOCK ? "本机" : "服务器")}
        </span>
        <span className="pixel-scene-weather-divider" />
        <Icon size={14} />
        {WEATHER_STYLES[weather].label}
      </span>
      <small>
        {effectiveLighting(settings).mode === "manual"
          ? `预览时段：${LIGHTING_PHASE_LABELS[phase]}`
          : LIGHTING_PHASE_LABELS[phase]}
      </small>
    </div>
  );
}

export function WeatherFrame({
  width,
  height,
  settings,
  phase,
  paused,
  clock = LOCAL_CLOCK,
}: {
  width: number;
  height: number;
  settings: SceneSettings;
  phase: LightingPhase;
  paused: boolean;
  clock?: RoomClock | undefined;
}) {
  const c = useRef<HTMLCanvasElement>(null);
  const config = effectiveLighting(settings),
    weather = config.weather ?? "sunny",
    enabled = config.weatherEffects !== false;
  const size = useMemo(() => weatherCanvasSize(width, height), [width, height]);
  const frames = useMemo(() => {
    if (!enabled) return [];
    diagnostics.weatherBuilds++;
    return Array.from({ length: 1 }, () => {
      const canvas = document.createElement("canvas");
      canvas.width = size.width;
      canvas.height = size.height;
      const ctx = canvas.getContext("2d");
      if (ctx)
        paintWeatherEdge(
          ctx,
          size.width,
          size.height,
          weather,
          phase,
          0,
          size.ratio,
        );
      return canvas;
    });
  }, [size, weather, phase, enabled]);
  useEffect(() => {
    const ctx = c.current?.getContext("2d"),
      source = frames[0];
    if (!ctx || !source) return;
    ctx.clearRect(0, 0, size.width, size.height);
    ctx.drawImage(source, 0, 0);
    diagnostics.weatherDraws++;
    c.current!.dataset.weatherBuilds = String(diagnostics.weatherBuilds);
    c.current!.dataset.weatherDraws = String(diagnostics.weatherDraws);
  }, [frames, size]);
  return (
    <div className="pixel-scene-weather-overlay">
      {enabled && (
        <canvas
          className="pixel-scene-weather-frame"
          ref={c}
          width={size.width}
          height={size.height}
          data-weather={weather}
          data-weather-phase={phase}
          data-weather-frame={0}
          data-weather-frame-count={frames.length}
          aria-hidden="true"
          tabIndex={-1}
        />
      )}
      <WeatherCaption
        weather={weather}
        settings={settings}
        phase={phase}
        paused={paused}
        clock={clock}
      />
    </div>
  );
}

export function OutdoorWeatherLayer({
  map,
  definitions,
  settings,
  phase,
  paused,
}: {
  map: RoomMap;
  definitions: ReadonlyMap<string, FurnitureDefinition>;
  settings: SceneSettings;
  phase: LightingPhase;
  paused: boolean;
}) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const config = effectiveLighting(settings),
    weather = config.weather ?? "sunny";
  const cloudy = cloudWeather(weather),
    kind = precipitation(weather);
  const resolution = kind
    ? PRECIPITATION_MAP_RESOLUTION
    : WEATHER_MAP_RESOLUTION;
  const geometry = useMemo(() => map.tiles.join(","), [map.tiles]);
  const windows = windowApertureSourceKey(map, definitions);
  // biome-ignore lint/correctness/useExhaustiveDependencies: Only map dimensions, terrain and indoor/outdoor mode determine exposed cells.
  const hasOutdoor = useMemo(
    () => outdoorCellIndexes(map).length > 0,
    [map.id, map.width, map.height, map.outdoor, geometry],
  );
  const enabled =
    config.weatherEffects !== false && hasOutdoor && (cloudy || kind !== null);
  // biome-ignore lint/correctness/useExhaustiveDependencies: Complete terrain and aperture signatures preserve the mask across presence-only map updates.
  const mask = useMemo(
    () => (enabled ? outsideMask(map, resolution, definitions) : null),
    [
      map.id,
      map.width,
      map.height,
      map.outdoor,
      map.wallHeight,
      geometry,
      windows,
      resolution,
      enabled,
    ],
  );
  const frame = useClipFrame(kind ? WEATHER_LOOP : WEATHER_SWAY, "down", {
    enabled: enabled && settings.animations && !settings.weakNetwork && !paused,
    restartKey: `${weather}:${phase}`,
  });
  const index = Number(frame.image ?? "0");
  const frameCount =
    settings.animations && !settings.weakNetwork ? WEATHER_FRAMES : 1;
  // biome-ignore lint/correctness/useExhaustiveDependencies: The mask is keyed by map geometry, which is the only map content used when baking these six frames.
  const frames = useMemo(() => {
    if (!mask) return [];
    if (cloudy) diagnostics.cloudBuilds++;
    else diagnostics.precipitationBuilds++;
    return Array.from({ length: frameCount }, (_, index) => {
      const canvas = document.createElement("canvas");
      canvas.width = mask.width;
      canvas.height = mask.height;
      const ctx = canvas.getContext("2d");
      if (ctx) {
        if (cloudy) paintCloudShadow(ctx, map, mask, phase, weather, index);
        else paintPrecipitation(ctx, mask, phase, weather, index);
      }
      return canvas;
    });
  }, [mask, weather, phase, frameCount, cloudy]);
  useEffect(() => {
    const ctx = canvas.current?.getContext("2d"),
      source = frames[index] ?? frames[0];
    if (!ctx || !source) return;
    ctx.clearRect(0, 0, source.width, source.height);
    ctx.drawImage(source, 0, 0);
    if (cloudy) diagnostics.cloudDraws++;
    else diagnostics.precipitationDraws++;
    canvas.current!.dataset.cloudBuilds = String(diagnostics.cloudBuilds);
    canvas.current!.dataset.precipitationBuilds = String(
      diagnostics.precipitationBuilds,
    );
  }, [frames, index, cloudy]);
  return enabled ? (
    <canvas
      className={`pixel-scene-outdoor-weather ${cloudy ? "pixel-scene-cloud-shadows" : "pixel-scene-outdoor-precipitation"}`}
      ref={canvas}
      width={map.width * resolution}
      height={map.height * resolution}
      data-weather-resolution={resolution}
      data-outdoor-weather={weather}
      data-outdoor-frame={index}
      data-cloud-frame={cloudy ? index : undefined}
      data-outdoor-frame-count={frames.length}
      data-outdoor-map={map.id}
      aria-hidden="true"
      tabIndex={-1}
    />
  ) : null;
}
