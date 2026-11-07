import { hourlyWeatherRuntime } from "./hourly-weather-runtime.js";

const WEATHER_CACHE_PREFIX = "yichen.identity-weather.v1";
const WEATHER_FRESH_MS = 60 * 60 * 1000;
const LOCATION_FRESH_MS = 24 * 60 * 60 * 1000;
const STALE_WEATHER_MS = 24 * 60 * 60 * 1000;

type WeatherCache = Readonly<{
  latitude: number;
  longitude: number;
  locationCapturedAt: number;
  temperatureC: number;
  weatherCode: number;
  observedAt: number;
}>;

export type HourlyWeather = Readonly<{
  status: "ready" | "stale" | "permission_denied" | "unavailable";
  label: string;
  temperatureC: number | null;
  observedAt: number | null;
}>;

const activeRequests = new Map<string, Promise<HourlyWeather>>();

export function loadHourlyWeather(personId: string): Promise<HourlyWeather> {
  if (personId.trim().length === 0) {
    return Promise.resolve(unavailableWeather(false));
  }
  const activeRequest = activeRequests.get(personId);
  if (activeRequest !== undefined) return activeRequest;
  const request = loadWeather(personId).finally(() => {
    activeRequests.delete(personId);
  });
  activeRequests.set(personId, request);
  return request;
}

export function weatherCodeLabel(code: number): string {
  if (code === 0) return "晴";
  if (code === 1) return "大致晴朗";
  if (code === 2) return "局部多云";
  if (code === 3) return "阴";
  if (code === 45 || code === 48) return "有雾";
  if (code >= 51 && code <= 57) return "毛毛雨";
  if (code >= 61 && code <= 67) return "有雨";
  if (code >= 71 && code <= 77) return "有雪";
  if (code >= 80 && code <= 82) return "阵雨";
  if (code >= 85 && code <= 86) return "阵雪";
  if (code >= 95 && code <= 99) return "雷雨";
  return "天气未知";
}

async function loadWeather(personId: string): Promise<HourlyWeather> {
  const now = Date.now();
  const cached = readCache(personId);
  if (cached !== null && now - cached.observedAt < WEATHER_FRESH_MS) {
    return fromCache(cached, "ready");
  }

  let location: Pick<WeatherCache, "latitude" | "longitude">;
  try {
    location =
      cached !== null && now - cached.locationCapturedAt < LOCATION_FRESH_MS
        ? cached
        : await locateOnce();
  } catch (cause) {
    if (cached !== null && now - cached.observedAt < STALE_WEATHER_MS) {
      return fromCache(cached, "stale");
    }
    return unavailableWeather(isPermissionDenied(cause));
  }

  try {
    const current = await requestWeather(location.latitude, location.longitude);
    const next: WeatherCache = {
      ...location,
      locationCapturedAt:
        cached !== null &&
        cached.latitude === location.latitude &&
        cached.longitude === location.longitude
          ? cached.locationCapturedAt
          : now,
      temperatureC: current.temperatureC,
      weatherCode: current.weatherCode,
      observedAt: now,
    };
    writeCache(personId, next);
    return fromCache(next, "ready");
  } catch {
    if (cached !== null && now - cached.observedAt < STALE_WEATHER_MS) {
      return fromCache(cached, "stale");
    }
    return unavailableWeather(false);
  }
}

function locateOnce(): Promise<Pick<WeatherCache, "latitude" | "longitude">> {
  if (typeof navigator === "undefined" || navigator.geolocation === undefined) {
    return Promise.reject(new Error("geolocation unavailable"));
  }
  return new Promise((resolve, reject) => {
    navigator.geolocation.getCurrentPosition(
      (position) =>
        resolve({
          latitude: roundCoordinate(position.coords.latitude),
          longitude: roundCoordinate(position.coords.longitude),
        }),
      reject,
      {
        enableHighAccuracy: false,
        maximumAge: LOCATION_FRESH_MS,
        timeout: 6000,
      },
    );
  });
}

function roundCoordinate(value: number): number {
  return Math.round(value * 100) / 100;
}

async function requestWeather(
  latitude: number,
  longitude: number,
): Promise<Readonly<{ temperatureC: number; weatherCode: number }>> {
  const current = await hourlyWeatherRuntime.current(latitude, longitude);
  return {
    temperatureC: current.temperature_c,
    weatherCode: current.weather_code,
  };
}

function fromCache(
  cached: WeatherCache,
  status: "ready" | "stale",
): HourlyWeather {
  return {
    status,
    label: weatherCodeLabel(cached.weatherCode),
    temperatureC: Math.round(cached.temperatureC),
    observedAt: cached.observedAt,
  };
}

function unavailableWeather(permissionDenied: boolean): HourlyWeather {
  return {
    status: permissionDenied ? "permission_denied" : "unavailable",
    label: permissionDenied ? "天气未授权" : "天气不可用",
    temperatureC: null,
    observedAt: null,
  };
}

function isPermissionDenied(cause: unknown): boolean {
  return (
    typeof cause === "object" &&
    cause !== null &&
    "code" in cause &&
    cause.code === 1
  );
}

function readCache(personId: string): WeatherCache | null {
  if (typeof localStorage === "undefined") return null;
  try {
    const raw = localStorage.getItem(hourlyWeatherCacheKey(personId));
    if (raw === null) return null;
    const value = JSON.parse(raw) as Partial<WeatherCache>;
    if (
      !finiteCoordinate(value.latitude, -90, 90) ||
      !finiteCoordinate(value.longitude, -180, 180) ||
      !nonNegativeNumber(value.locationCapturedAt) ||
      !finiteNumber(value.temperatureC) ||
      !nonNegativeNumber(value.weatherCode) ||
      !nonNegativeNumber(value.observedAt)
    ) {
      return null;
    }
    return value as WeatherCache;
  } catch {
    return null;
  }
}

function writeCache(personId: string, value: WeatherCache) {
  if (typeof localStorage === "undefined") return;
  try {
    localStorage.setItem(
      hourlyWeatherCacheKey(personId),
      JSON.stringify(value),
    );
  } catch {
    // Weather is optional; unavailable local storage must not affect the shell.
  }
}

export function hourlyWeatherCacheKey(personId: string): string {
  return `${WEATHER_CACHE_PREFIX}.${encodeURIComponent(personId)}`;
}

function finiteCoordinate(
  value: unknown,
  minimum: number,
  maximum: number,
): value is number {
  return finiteNumber(value) && value >= minimum && value <= maximum;
}

function finiteNumber(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value);
}

function nonNegativeNumber(value: unknown): value is number {
  return finiteNumber(value) && value >= 0;
}
