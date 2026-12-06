import assert from "node:assert/strict";
import test from "node:test";

import { effectAttributes, standardEffects } from "../src/design/effects.js";

test("standard effects expose a closed declarative registry", () => {
  assert.deepEqual(Object.keys(standardEffects), [
    "none",
    "fade_in",
    "corner_pop",
    "press_feedback",
  ]);
  assert.equal(Object.isFrozen(standardEffects), true);
  assert.deepEqual(effectAttributes("press_feedback"), {
    "data-effect": "press_feedback",
  });
});
