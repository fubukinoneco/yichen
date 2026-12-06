import assert from "node:assert/strict";
import test from "node:test";

import {
  magnetGuides,
  overlappingWindowPairs,
  snapResizedWindowRect,
  snapWindowRect,
  WINDOW_MAGNET_GAP,
  WINDOW_MAGNET_RELEASE_MS,
} from "../src/windows/window-layout.js";
import type { DesktopWindowRecord } from "../src/windows/window-state.js";

function record(
  id: string,
  x: number,
  y: number,
  width = 200,
  height = 160,
): DesktopWindowRecord {
  return {
    id,
    desktopId: "desktop.main",
    hidden: false,
    kind: "workspace_summary",
    contextRef: id,
    title: id,
    rect: { x, y, width, height },
    minWidth: 100,
    minHeight: 80,
    maxWidth: null,
    maxHeight: null,
    resizable: true,
    locked: false,
    zIndex: 1,
    maximized: false,
    restoreRect: null,
  };
}

test("magnet release uses the one second hold threshold", () => {
  assert.equal(WINDOW_MAGNET_RELEASE_MS, 1_000);
});

test("magnetic move leaves a stable visual gap between nearby windows", () => {
  const one = record("one", 100, 100);
  const two = record("two", 312, 110);
  const windows = [one, two];
  const snapped = snapWindowRect(two.rect, "two", windows, {
    width: 900,
    height: 600,
  });
  assert.equal(snapped.x, 100 + 200 + WINDOW_MAGNET_GAP);
  const guides = magnetGuides([one, { ...two, rect: snapped }]);
  assert.equal(
    guides.some((guide) => guide.orientation === "vertical"),
    true,
  );
});

test("magnetic resize attaches the dragged parallel edge", () => {
  const windows = [record("one", 100, 100), record("two", 320, 100)];
  const resized = snapResizedWindowRect(
    { x: 100, y: 100, width: 216, height: 160 },
    "one",
    "e",
    windows,
  );
  assert.equal(resized.width, 320 - WINDOW_MAGNET_GAP - 100);
});

test("overlap detection blocks only intersecting rectangles", () => {
  assert.deepEqual(
    overlappingWindowPairs([
      record("one", 0, 0),
      record("two", 100, 80),
      record("three", 500, 300),
    ]),
    [["one", "two"]],
  );
});
