import assert from "node:assert/strict";
import test from "node:test";

import {
  AI_DESKTOP_WINDOW_ID,
  aiDesktopPointerIntent,
  frameworkDesktopAiActivityContext,
  shouldShowContextualAiFloat,
} from "../src/ai/ai-surface-policy.js";

test("desktop AI uses one stable window identity and the framework desktop context", () => {
  assert.equal(AI_DESKTOP_WINDOW_ID, "system-window:ai-conversation");
  assert.deepEqual(frameworkDesktopAiActivityContext("workspace-local"), {
    surfaceKind: "desktop",
    surfaceId: "desktop:workspace-local",
    title: "易辰框架桌面",
    component: null,
    scope: "desktop",
    moduleId: "system.desktop",
  });
});

test("desktop clicks never toggle the contextual float and right click requests one standard window", () => {
  assert.equal(aiDesktopPointerIntent(0), "none");
  assert.equal(aiDesktopPointerIntent(1), "none");
  assert.equal(aiDesktopPointerIntent(2), "open_standard_window");
});

test("contextual AI float is limited to authenticated full-page surfaces", () => {
  assert.equal(shouldShowContextualAiFloat("settings", true), true);
  assert.equal(shouldShowContextualAiFloat(AI_DESKTOP_WINDOW_ID, true), false);
  assert.equal(shouldShowContextualAiFloat(null, true), false);
  assert.equal(shouldShowContextualAiFloat("settings", false), false);
});
