import assert from "node:assert/strict";
import test from "node:test";

import { createFrontendBuildInfo } from "../src/core/build-info.js";
import { formatReleaseVersion } from "../src/core/release-version.js";

test("release display retains every segment and pads the last two to at least two digits", () => {
  for (const [version, display] of [
    ["0.0.0", "0.00.00"],
    ["0.1.3", "0.01.03"],
    [" 000.001.003 ", "0.01.03"],
    ["12.34.56", "12.34.56"],
    ["0.100.103", "0.100.103"],
    ["0.1.3-preview.7+local.4", "0.01.03-preview.7+local.4"],
    ["9007199254740993.1.3", "9007199254740993.01.03"],
  ] as const) {
    assert.equal(formatReleaseVersion(version), display);
  }
});

test("historical non-triplet labels remain unchanged instead of inventing a numeric version", () => {
  for (const version of [
    "",
    "legacy",
    "0.1",
    "0.1.3.4",
    "-1.2.3",
    "0.-1.3",
    "0.1.-3",
    "0.1.2e3",
    "v0.1.3",
    "+0.1.3",
    "0. 1.3",
    "\u0660.1.3",
    "0.1.3-",
    "0.1.3+",
  ]) {
    assert.equal(formatReleaseVersion(` ${version} `), version);
  }
});

test("release display does not change the version supplied to runtime or packaging contracts", () => {
  const info = createFrontendBuildInfo("0.1.3");
  assert.equal(formatReleaseVersion(info.uiVersion), "0.01.03");
  assert.equal(info.uiVersion, "0.1.3");
});
