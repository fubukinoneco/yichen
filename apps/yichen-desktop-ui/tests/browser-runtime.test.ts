import assert from "node:assert/strict";
import test from "node:test";

import {
  normalizeBrowserAddress,
  normalizeBrowserSurfaceOpacityPercent,
} from "../src/platform/browser-runtime.js";

test("browser address normalization accepts only navigable HTTP(S) URLs", () => {
  assert.equal(normalizeBrowserAddress("example.com"), "https://example.com/");
  assert.equal(
    normalizeBrowserAddress(" localhost:7860/path "),
    "https://localhost:7860/path",
  );
  assert.equal(
    normalizeBrowserAddress("http://127.0.0.1:3000"),
    "http://127.0.0.1:3000/",
  );
  assert.equal(
    normalizeBrowserAddress("https://例子.测试/路径"),
    "https://xn--fsqu00a.xn--0zwm56d/%E8%B7%AF%E5%BE%84",
  );

  for (const invalid of [
    "",
    "javascript:alert(1)",
    "file:///C:/secret.txt",
    "data:text/html,hello",
    "tauri://localhost",
    "mailto:user@example.com",
  ]) {
    assert.throws(() => normalizeBrowserAddress(invalid));
  }
});

test("browser surface opacity uses the native contract percentage range", () => {
  assert.equal(normalizeBrowserSurfaceOpacityPercent(55.4), 55);
  assert.equal(normalizeBrowserSurfaceOpacityPercent(0), 20);
  assert.equal(normalizeBrowserSurfaceOpacityPercent(140), 100);
  assert.equal(normalizeBrowserSurfaceOpacityPercent(Number.NaN), 100);
});
