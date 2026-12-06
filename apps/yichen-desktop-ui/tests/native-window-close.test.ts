import assert from "node:assert/strict";
import test from "node:test";

import { listenForNativeWindowClose } from "../src/platform/native-window-close.js";

test("native close bridge is inert outside the desktop runtime", async () => {
  let requested = 0;
  const unlisten = await listenForNativeWindowClose(() => {
    requested += 1;
  });
  unlisten();
  assert.equal(requested, 0);
});
