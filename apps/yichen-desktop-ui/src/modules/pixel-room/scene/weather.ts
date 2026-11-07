import { wallCells } from "./autotile.js";
import { indoorCell, PHASE_STYLE } from "./lighting.js";
import type {
  AnimationClip,
  FurnitureDefinition,
  LightingPhase,
  RoomMap,
  WeatherKind,
} from "./types.js";
import { mapWindowApertures } from "./window-light.js";

export const WEATHER_FRAMES = 6;
export const WEATHER_FRAME_MS = 1500;
export const WEATHER_LOOP: AnimationClip = {
  frames: ["0", "1", "2", "3", "4", "5"],
  frameMs: WEATHER_FRAME_MS,
  playback: "loop",
};
export const WEATHER_SWAY: AnimationClip = {
  frames: ["0", "1", "2", "3", "4", "5", "4", "3", "2", "1"],
  frameMs: WEATHER_FRAME_MS,
  playback: "loop",
};
export const EDGE_TONES: Record<LightingPhase, { tint: string; rain: string }> =
  {
    "deep-night": { tint: "#30496130", rain: "#b9d9edb3" },
    dawn: { tint: "#7e819a24", rain: "#ccd5ecb3" },
    morning: { tint: "#eedca71c", rain: "#d1e8eeb3" },
    noon: { tint: "#e8eee21a", rain: "#c3e5f0b3" },
    afternoon: { tint: "#efc89524", rain: "#e1dfd4b3" },
    evening: { tint: "#596a8130", rain: "#b9cde2b3" },
  };

export function precipitation(weather: WeatherKind) {
  return weather.includes("rain")
    ? "rain"
    : weather.includes("snow")
      ? "snow"
      : null;
}
export function cloudWeather(weather: WeatherKind) {
  return weather === "partly-cloudy" || weather === "overcast";
}
export function edgeBand(width: number, height: number) {
  return Math.min(100, Math.max(32, Math.min(width, height) * 0.15));
}
export function weatherCanvasSize(width: number, height: number) {
  const ratio = Math.min(
    0.5,
    800 / Math.max(1, width),
    500 / Math.max(1, height),
  );
  return {
    width: Math.max(1, Math.ceil(width * ratio)),
    height: Math.max(1, Math.ceil(height * ratio)),
    ratio,
  };
}

function featherEdges(
  c: CanvasRenderingContext2D,
  width: number,
  height: number,
  pixelScale: number,
) {
  const mask = document.createElement("canvas");
  mask.width = width;
  mask.height = height;
  const m = mask.getContext("2d")!;
  const band = edgeBand(width / pixelScale, height / pixelScale) * pixelScale;
  for (const [x0, y0, x1, y1, x, y, w, h] of [
    [0, 0, 0, band, 0, 0, width, band],
    [0, height, 0, height - band, 0, height - band, width, band],
    [0, 0, band, 0, 0, 0, band, height],
    [width, 0, width - band, 0, width - band, 0, band, height],
  ] as const) {
    const gradient = m.createLinearGradient(x0, y0, x1, y1);
    gradient.addColorStop(0, "#fff");
    gradient.addColorStop(0.55, "#ffffffb3");
    gradient.addColorStop(1, "#fff0");
    m.fillStyle = gradient;
    m.fillRect(x, y, w, h);
  }
  c.globalCompositeOperation = "destination-in";
  c.drawImage(mask, 0, 0);
  c.globalCompositeOperation = "source-over";
}

function paintSunRays(
  c: CanvasRenderingContext2D,
  width: number,
  height: number,
  phase: LightingPhase,
  frame: number,
) {
  const daylight = PHASE_STYLE[phase].sun;
  if (!daylight) return;
  const ray = document.createElement("canvas");
  ray.width = 48;
  ray.height = 128;
  const r = ray.getContext("2d")!;
  const warm =
    phase === "dawn" || phase === "afternoon" ? "255,224,158" : "255,248,221";
  const across = r.createLinearGradient(0, 0, ray.width, 0);
  across.addColorStop(0, `rgba(${warm},0)`);
  across.addColorStop(0.3, `rgba(${warm},.45)`);
  across.addColorStop(0.5, `rgba(${warm},.72)`);
  across.addColorStop(0.7, `rgba(${warm},.45)`);
  across.addColorStop(1, `rgba(${warm},0)`);
  r.fillStyle = across;
  r.fillRect(0, 0, ray.width, ray.height);
  const length = r.createLinearGradient(0, 0, 0, ray.height);
  length.addColorStop(0, "#fff");
  length.addColorStop(0.22, "#ffffffd0");
  length.addColorStop(0.65, "#ffffff60");
  length.addColorStop(1, "#fff0");
  r.globalCompositeOperation = "destination-in";
  r.fillStyle = length;
  r.fillRect(0, 0, ray.width, ray.height);
  const afternoon = phase === "afternoon",
    drift = Math.sin((frame / 5) * Math.PI) * width * 0.012;
  for (let i = 0; i < 4; i++) {
    c.save();
    c.translate(
      width * (afternoon ? 0.08 + i * 0.14 : 0.92 - i * 0.14) + drift,
      -height * 0.05,
    );
    c.rotate(afternoon ? -0.36 : 0.36);
    c.globalAlpha = daylight * (0.9 + (i % 2) * 0.1);
    c.drawImage(
      ray,
      -width * 0.055,
      0,
      width * (0.1 + (i % 2) * 0.035),
      height * (0.6 + (i % 2) * 0.16),
    );
    c.restore();
  }
}

/** Only sunshine lives at the camera edge; precipitation and clouds belong to the map. */
export function paintWeatherEdge(
  c: CanvasRenderingContext2D,
  width: number,
  height: number,
  weather: WeatherKind,
  phase: LightingPhase,
  frame: number,
  pixelScale = 0.5,
) {
  c.clearRect(0, 0, width, height);
  c.globalAlpha = 0.5;
  c.fillStyle = EDGE_TONES[phase].tint;
  c.fillRect(0, 0, width, height);
  if (weather === "sunny") paintSunRays(c, width, height, phase, frame);
  c.globalAlpha = 1;
  featherEdges(c, width, height, pixelScale);
}

export const WEATHER_MAP_RESOLUTION = 8;
export const PRECIPITATION_MAP_RESOLUTION = 16;
export const CLOUD_SHADOW_STRENGTH = {
  "partly-cloudy": 0.22,
  overcast: 0.13,
} as const;
export function outdoorCellIndexes(map: RoomMap): number[] {
  return map.tiles.flatMap((tile, index) =>
    tile !== "wall" && !indoorCell(map, index) ? [index] : [],
  );
}

export function outsideMask(
  map: RoomMap,
  pixelsPerCell: number,
  definitions?: ReadonlyMap<string, FurnitureDefinition>,
): HTMLCanvasElement {
  const mask = document.createElement("canvas");
  mask.width = map.width * pixelsPerCell;
  mask.height = map.height * pixelsPerCell;
  const c = mask.getContext("2d")!;
  c.fillStyle = "#fff";
  for (const index of outdoorCellIndexes(map)) {
    c.fillRect(
      (index % map.width) * pixelsPerCell,
      Math.floor(index / map.width) * pixelsPerCell,
      pixelsPerCell,
      pixelsPerCell,
    );
  }
  const ground = document.createElement("canvas");
  ground.width = mask.width;
  ground.height = mask.height;
  ground.getContext("2d")!.drawImage(mask, 0, 0);
  for (const wall of wallCells(map)) {
    c.clearRect(
      wall.x * pixelsPerCell,
      wall.renderY * pixelsPerCell,
      pixelsPerCell,
      wall.renderHeight * pixelsPerCell,
    );
  }
  // Restore only the outdoor ground visible through a real transparent window pane.
  const panes = definitions ? mapWindowApertures(map, definitions) : [];
  if (panes.length) {
    c.save();
    c.beginPath();
    for (const pane of panes)
      c.rect(
        pane.x * pixelsPerCell,
        pane.y * pixelsPerCell,
        pane.width * pixelsPerCell,
        pane.height * pixelsPerCell,
      );
    c.clip();
    c.drawImage(ground, 0, 0);
    c.restore();
  }
  return mask;
}

export function paintCloudShadow(
  c: CanvasRenderingContext2D,
  _map: RoomMap,
  mask: HTMLCanvasElement,
  phase: LightingPhase,
  weather: WeatherKind,
  frame: number,
) {
  const width = mask.width,
    height = mask.height;
  c.clearRect(0, 0, width, height);
  const strength =
    weather === "partly-cloudy"
      ? CLOUD_SHADOW_STRENGTH["partly-cloudy"]
      : CLOUD_SHADOW_STRENGTH.overcast;
  const size = WEATHER_MAP_RESOLUTION;
  const drift = (frame - 2.5) * size * 0.28;
  for (
    let y = -size * 4, row = 0;
    y < height + size * 4;
    y += size * 6, row++
  ) {
    for (
      let x = -size * 5, column = 0;
      x < width + size * 5;
      x += size * 7, column++
    ) {
      const seed =
        Math.abs(
          Math.imul(row + 3, 73856093) ^ Math.imul(column + 5, 19349663),
        ) % 17;
      c.save();
      c.translate(
        x + (row % 2) * size * 3 + (seed % 5) * size * 0.35 + drift,
        y + (seed % 7) * size * 0.3 + drift * 0.4,
      );
      c.rotate(((seed % 5) - 2) * 0.08);
      c.scale(
        size * (4.2 + (seed % 3) * 0.6),
        size * (1.6 + (seed % 2) * 0.45),
      );
      const gradient = c.createRadialGradient(0, 0, 0.1, 0, 0, 1);
      gradient.addColorStop(
        0,
        `rgba(27,45,60,${strength * Math.max(0.5, PHASE_STYLE[phase].sun)})`,
      );
      gradient.addColorStop(0.45, `rgba(27,45,60,${strength * 0.55})`);
      gradient.addColorStop(1, "rgba(27,45,60,0)");
      c.fillStyle = gradient;
      c.fillRect(-1, -1, 2, 2);
      c.restore();
    }
  }
  c.globalCompositeOperation = "destination-in";
  c.drawImage(mask, 0, 0);
  c.globalCompositeOperation = "source-over";
}

export function paintPrecipitation(
  c: CanvasRenderingContext2D,
  mask: HTMLCanvasElement,
  phase: LightingPhase,
  weather: WeatherKind,
  frame: number,
) {
  const width = mask.width,
    height = mask.height,
    kind = precipitation(weather);
  c.clearRect(0, 0, width, height);
  if (!kind) return;
  const heavy = weather.startsWith("heavy"),
    count = Math.ceil((width * height) / (heavy ? 460 : 1200));
  const snow = kind === "snow",
    progress = frame / WEATHER_FRAMES;
  c.fillStyle = snow
    ? heavy
      ? "#f2f7f012"
      : "#f2f7f008"
    : heavy
      ? "#39596c16"
      : "#39596c0b";
  c.fillRect(0, 0, width, height);
  c.strokeStyle = EDGE_TONES[phase].rain;
  c.lineWidth = heavy ? 0.8 : 0.6;
  c.fillStyle = "#f6faf0dc";
  c.lineCap = "round";
  for (let index = 0; index < count; index++) {
    const x =
      (((index * 146.74 +
        (snow ? Math.sin(progress * Math.PI * 2 + index) * 4 : -progress * 8)) %
        width) +
        width) %
      width;
    const y = (index * 83.66 + progress * (snow ? 14 : 38)) % height;
    if (!snow) {
      c.beginPath();
      c.moveTo(x, y);
      c.lineTo(x - 1.2, y + (heavy ? 5 : 3.5));
      c.stroke();
    } else {
      const large = index % 5 === 0;
      c.fillRect(
        Math.round(x),
        Math.round(y),
        large ? 1.4 : 0.8,
        large ? 1.4 : 0.8,
      );
      if (large) {
        c.fillRect(Math.round(x) - 0.5, Math.round(y) + 0.4, 2.4, 0.6);
      }
    }
  }
  c.globalCompositeOperation = "destination-in";
  c.drawImage(mask, 0, 0);
  c.globalCompositeOperation = "source-over";
}
