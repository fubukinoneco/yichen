import assert from "node:assert/strict";
import test from "node:test";

import { createFrontendBuildInfo } from "../src/core/build-info.js";

test("build info exposes stable product identity", () => {
  assert.deepEqual(createFrontendBuildInfo("0.1.0"), {
    productName: "易辰",
    uiVersion: "0.1.0",
    runtimeConnected: false,
  });
});

test("build info rejects an empty version", () => {
  assert.throws(() => createFrontendBuildInfo("  "), /must not be empty/);
});
