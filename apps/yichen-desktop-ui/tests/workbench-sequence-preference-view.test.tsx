import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { act } from "react";
import { SequencePreferenceSettings } from "../src/components/settings/llm-workbench/sequence-preference.js";

test("unknown preference save locks further writes until an explicit status read", async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<div id='root'></div>");
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [key, value] of Object.entries({ window: dom.window, document: dom.window.document, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { value, configurable: true, writable: true });
  }
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(dom.window.document.getElementById("root")!);
  let reads = 0;
  let writes = 0;
  let enabled = true;
  const pending: boolean[] = [];
  const onPending = (value: boolean) => pending.push(value);
  try {
    await act(async () => root.render(<SequencePreferenceSettings onPending={onPending} runtime={{
      read: async () => { reads += 1; return { enabled, revision: enabled ? 0 : 1 }; },
      write: async (next, revision) => { writes += 1; assert.equal(revision, 0); enabled = next; throw new Error("reply_lost"); },
    }} />));
    const input = dom.window.document.querySelector("input")!;
    assert.equal(input.checked, true);
    await act(async () => input.click());
    assert.equal(writes, 1);
    assert.equal(input.disabled, true);
    assert.equal(pending.at(-1), true);
    await act(async () => input.click());
    assert.equal(writes, 1);
    assert.equal(reads, 1);
    await act(async () => dom.window.document.querySelector("button")!.click());
    assert.equal(reads, 2);
    assert.equal(writes, 1);
    assert.equal(input.checked, false);
    assert.equal(input.disabled, false);
    assert.equal(pending.at(-1), false);
  } finally {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [key, descriptor] of previous) {
      if (descriptor === undefined) Reflect.deleteProperty(globalThis, key);
      else Object.defineProperty(globalThis, key, descriptor);
    }
  }
});
