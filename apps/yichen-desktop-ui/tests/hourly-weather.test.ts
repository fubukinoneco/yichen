import assert from "node:assert/strict";
import test from "node:test";

import {
  hourlyWeatherCacheKey,
  weatherCodeLabel,
} from "../src/platform/hourly-weather.js";

test("WMO weather codes are grouped into concise shell labels", () => {
  assert.equal(weatherCodeLabel(0), "晴");
  assert.equal(weatherCodeLabel(3), "阴");
  assert.equal(weatherCodeLabel(63), "有雨");
  assert.equal(weatherCodeLabel(95), "雷雨");
  assert.equal(weatherCodeLabel(500), "天气未知");
});

test("weather cache remains isolated by authenticated identity", () => {
  assert.notEqual(
    hourlyWeatherCacheKey("person-a"),
    hourlyWeatherCacheKey("person-b"),
  );
});
