import assert from "node:assert/strict";
import test from "node:test";
import { ScopeFence } from "../frontend/src/scope-fence.mjs";

test("retired identity/source/view replies cannot enter the current projection", async () => {
  const fence = new ScopeFence();
  const old = fence.capture();
  fence.retire();
  const current = fence.capture();
  assert.equal(old(), false);
  assert.equal(current(), true);
  fence.retire();
  assert.equal(current(), false);
});
