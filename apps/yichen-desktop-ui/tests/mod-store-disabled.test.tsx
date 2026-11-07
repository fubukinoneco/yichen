import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { act } from "react";

const { JSDOM } = createRequire(import.meta.url)("jsdom");

test("unavailable repository renders disabled actions without querying or starting work", async () => {
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://preview.invalid/" });
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [key, value] of Object.entries({ window: dom.window, document: dom.window.document,
    HTMLElement: dom.window.HTMLElement, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
  }
  const { createRoot } = await import("react-dom/client");
  const { ModStorePanel } = await import("../src/components/mod-store/mod-store-panel.js");
  const { modStoreRuntime } = await import("../src/platform/mod-store-runtime.js");
  const originals = { ...modStoreRuntime };
  let calls = 0;
  const fail = async () => { calls++; throw new Error("repository must remain inactive"); };
  Object.assign(modStoreRuntime, Object.fromEntries(Object.keys(originals).map(key => [key, fail])));
  const root = createRoot(dom.window.document.getElementById("root")!);
  try {
    await act(async () => { root.render(<ModStorePanel onRefreshInstalledWorkspace={fail} />); });
    const buttons = [...dom.window.document.querySelectorAll("button")] as HTMLButtonElement[];
    assert.equal(buttons.length, 4);
    assert.ok(buttons.every(button => button.disabled));
    await act(async () => { for (const button of buttons) button.click(); });
    assert.equal(calls, 0);
  } finally {
    await act(async () => root.unmount());
    Object.assign(modStoreRuntime, originals);
    for (const [key, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
    dom.window.close();
  }
});
