import type {
  FurnitureDefinition,
  FurnitureLight,
  FurnitureShadow,
  LightingPhase,
  LightingSettings,
  WeatherKind,
} from "./types.js";

export const LIGHTING_PHASE_LABELS: Record<LightingPhase, string> = {
  "deep-night": "深夜",
  dawn: "凌晨",
  morning: "早上",
  noon: "中午",
  afternoon: "下午",
  evening: "晚上",
};
export const LIGHTING_PHASE_START_HOURS = [0, 4, 7, 11, 14, 18] as const;
export const WEATHER_STYLES: Readonly<
  Record<
    WeatherKind,
    { label: string; ambientDarkness: number; sunlight: number }
  >
> = {
  sunny: { label: "晴天", ambientDarkness: 0, sunlight: 1 },
  "partly-cloudy": { label: "多云", ambientDarkness: 0.04, sunlight: 0.65 },
  overcast: { label: "阴天", ambientDarkness: 0.1, sunlight: 0.25 },
  "light-rain": { label: "小雨", ambientDarkness: 0.11, sunlight: 0.2 },
  "heavy-rain": { label: "大雨", ambientDarkness: 0.18, sunlight: 0.06 },
  "light-snow": { label: "小雪", ambientDarkness: 0.08, sunlight: 0.45 },
  "heavy-snow": { label: "大雪", ambientDarkness: 0.15, sunlight: 0.18 },
};
export const DEFAULT_LIGHTING_SETTINGS: Readonly<LightingSettings> = {
  enabled: true,
  shadows: true,
  mode: "auto",
  phase: "noon",
  weather: "sunny",
  weatherEffects: true,
};

export function defaultLightingSettings(): LightingSettings {
  return { ...DEFAULT_LIGHTING_SETTINGS };
}

export function defaultFurnitureShadow(
  definition: FurnitureDefinition,
): FurnitureShadow {
  return {
    enabled: (definition.layer ?? "object") === "object",
    width: Math.max(0.5, definition.width * 0.85),
    depth: Math.max(0.25, definition.height * 0.4),
    opacity: 0.22,
  };
}

export function defaultFurnitureLight(
  definition: FurnitureDefinition,
): FurnitureLight | undefined {
  const cell = {
    x: Math.floor(definition.width / 2),
    y: Math.floor(definition.height / 2),
  };
  if (definition.id === "window")
    return {
      enabled: true,
      kind: "window",
      cell,
      color: "#fff5d7",
      radius: 6,
      intensity: 0.7,
    };
  if (definition.id === "lamp")
    return {
      enabled: true,
      kind: "lamp",
      cell,
      color: "#ffe3a3",
      radius: 6,
      intensity: 0.95,
      activeActionIds: ["animate"],
    };
  if (definition.id === "fireplace")
    return {
      enabled: true,
      kind: "lamp",
      cell,
      color: "#ffce86",
      radius: 7,
      intensity: 1,
      activeActionIds: ["animate"],
    };
  return undefined;
}
