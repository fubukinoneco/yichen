import assert from "node:assert/strict";
import test from "node:test";

import {
  canAcceptAiAttachmentCount,
  menuKeyboardAction,
  opensMenuFromTrigger,
  pointInsideBounds,
} from "../src/ai/ai-floating-interaction.js";

test("drop availability permits active runs but respects staging and capacity", () => {
  assert.equal(canAcceptAiAttachmentCount(null, false, 15, 1), true);
  assert.equal(canAcceptAiAttachmentCount(null, false, 15, 2), false);
  assert.equal(canAcceptAiAttachmentCount("request-01", false, 0, 1), true);
  assert.equal(canAcceptAiAttachmentCount(null, true, 0, 1), false);
  assert.equal(canAcceptAiAttachmentCount(null, false, 0, 0), false);
});

test("native drag coordinates activate only inside the AI panel bounds", () => {
  const bounds = { left: 100, top: 50, right: 500, bottom: 450 };
  assert.equal(pointInsideBounds(bounds, 100, 50), true);
  assert.equal(pointInsideBounds(bounds, 500, 450), true);
  assert.equal(pointInsideBounds(bounds, 99, 200), false);
  assert.equal(pointInsideBounds(bounds, 200, 451), false);
  assert.equal(pointInsideBounds(bounds, Number.NaN, 100), false);
});

test("attachment menus support cyclic arrows, edge keys and Escape", () => {
  assert.deepEqual(menuKeyboardAction("ArrowDown", 2, 3), {
    type: "focus",
    index: 0,
  });
  assert.deepEqual(menuKeyboardAction("ArrowUp", 0, 3), {
    type: "focus",
    index: 2,
  });
  assert.deepEqual(menuKeyboardAction("Home", 2, 3), {
    type: "focus",
    index: 0,
  });
  assert.deepEqual(menuKeyboardAction("End", 0, 3), {
    type: "focus",
    index: 2,
  });
  assert.deepEqual(menuKeyboardAction("Escape", 0, 3), { type: "close" });
  assert.equal(menuKeyboardAction("Tab", 0, 3), null);
  assert.equal(opensMenuFromTrigger("ArrowDown"), true);
  assert.equal(opensMenuFromTrigger("ArrowUp"), true);
  assert.equal(opensMenuFromTrigger("Enter"), false);
});
