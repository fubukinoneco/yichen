import assert from "node:assert/strict";
import test from "node:test";

import { createHourlyWeatherRuntime } from "../src/platform/hourly-weather-runtime.js";

test("weather runtime uses the standard desktop command boundary", async () => {
  const calls: Array<
    Readonly<{ tauri: string; protocol: string; payload: unknown }>
  > = [];
  const runtime = createHourlyWeatherRuntime(
    async (tauri, protocol, payload) => {
      calls.push({ tauri, protocol, payload });
      return { temperature_c: 23.5, weather_code: 1 };
    },
  );

  assert.deepEqual(await runtime.current(22.32, 114.17), {
    temperature_c: 23.5,
    weather_code: 1,
  });
  assert.deepEqual(calls, [
    {
      tauri: "hourly_weather_current",
      protocol: "weather.hourly_current",
      payload: { latitude: 22.32, longitude: 114.17 },
    },
  ]);
});
