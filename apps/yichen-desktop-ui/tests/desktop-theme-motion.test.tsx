import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { act } from "react";
import { ThemeMotion } from "../src/design/theme-motion.js";

const { JSDOM } = createRequire(import.meta.url)("jsdom");

test("glass animation is visibility-gated and removes listeners without polling or backend work", async () => {
  const dom = new JSDOM("<!doctype html><div id='root'></div>");
  const descriptors = new Map<string, PropertyDescriptor | undefined>();
  for (const [key, value] of Object.entries({ window: dom.window, document: dom.window.document, IS_REACT_ACT_ENVIRONMENT: true })) {
    descriptors.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
  }
  let visible = true;
  let focused = true;
  Object.defineProperty(dom.window.document, "hidden", { get: () => !visible });
  dom.window.document.hasFocus = () => focused;
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(dom.window.document.getElementById("root")!);
  const enabled = () => dom.window.document.documentElement.hasAttribute("data-glass-active");
  const dispatch = async (target: EventTarget, name: string) => {
    await act(async () => { target.dispatchEvent(new dom.window.Event(name)); });
  };
  try {
    await act(async () => root.render(<ThemeMotion enabled />));
    assert.equal(enabled(), true);
    focused = false;
    await dispatch(dom.window, "blur");
    assert.equal(enabled(), false);
    focused = true;
    await dispatch(dom.window, "focus");
    assert.equal(enabled(), true);
    visible = false;
    await dispatch(dom.window.document, "visibilitychange");
    assert.equal(enabled(), false);
    visible = true;
    await dispatch(dom.window.document, "visibilitychange");
    assert.equal(enabled(), true);
    await act(async () => root.render(<ThemeMotion enabled={false} />));
    await dispatch(dom.window, "focus");
    assert.equal(enabled(), false);
    await act(async () => root.render(<ThemeMotion enabled />));
    assert.equal(enabled(), true);
  } finally {
    await act(async () => root.unmount());
    assert.equal(enabled(), false);
    dom.window.close();
    for (const [key, descriptor] of descriptors) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
  }
});
