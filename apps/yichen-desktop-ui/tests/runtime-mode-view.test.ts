import assert from "node:assert/strict";
import test from "node:test";

import { runtimeModeLabel } from "../src/core/runtime-mode-view.js";

test("runtime modes use concise Windows desktop labels", () => {
  assert.equal(runtimeModeLabel("personal"), "个人模式");
  assert.equal(runtimeModeLabel("server"), "服务器模式");
  assert.equal(runtimeModeLabel("hybrid"), "混合模式");
});
