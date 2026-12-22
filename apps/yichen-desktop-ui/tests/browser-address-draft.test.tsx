import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test, { type TestContext } from "node:test";
import { act } from "react";
import type { BrowserRuntimeSnapshot } from "../../../.tmp/yichen-contracts/index.js";
import { BrowserWindowView } from "../src/components/browser/browser-window-view.js";
import type { BrowserSurfaceRuntime } from "../src/platform/browser-runtime.js";

async function setup(t: TestContext) {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<main></main>");
  const doc = dom.window.document as Document;
  const saved = new Map<string, PropertyDescriptor | undefined>();
  for (const [key, value] of Object.entries({ window: dom.window, document: doc, IS_REACT_ACT_ENVIRONMENT: true })) {
    saved.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { value, configurable: true, writable: true });
  }
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(doc.querySelector("main")!);
  t.after(async () => {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [key, value] of saved) {
      if (value) Object.defineProperty(globalThis, key, value);
      else Reflect.deleteProperty(globalThis, key);
    }
  });
  const id = "browser-0000000000000001";
  const snapshot = (url: string): BrowserRuntimeSnapshot => ({
    schema_version: 1, scope: "local_personal", blocked_popups: [],
    instances: [{ browser_instance_id: id, current_url: url, title: url, last_successful_url: url,
      navigation_state: "ready", execution_state: "running", created_at_unix_ms: 1n, last_used_at_unix_ms: 2n }],
  });
  const unused = async (): Promise<never> => { throw new Error("unused"); };
  const requests: string[] = [], projected: (string | null)[] = [];
  let complete!: (result: BrowserRuntimeSnapshot) => void;
  let broadcast!: (result: BrowserRuntimeSnapshot) => void;
  const runtime: BrowserSurfaceRuntime = {
    snapshot: async () => snapshot("https://start.example/"),
    navigate: async (_, url) => { requests.push(url); return new Promise(resolve => { complete = resolve; }); },
    subscribe: async (onUpdate) => { broadcast = onUpdate; return () => {}; },
    subscribeSurfaceFocus: async () => () => {}, syncSurface: unused, releaseSurface: unused,
  };
  await act(async () => root.render(<BrowserWindowView runtime={runtime} browserInstanceId={id} initialUrl={null}
    onSnapshotChange={result => projected.push(result.instances[0]!.current_url)} />));
  const input = doc.querySelector("input")!;
  return {
    requests, input, projected,
    type: (url: string) => act(async () => {
      input.focus();
      Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, "value")!.set!.call(input, url);
      input.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
    }),
    submit: () => act(async () => { input.form!.dispatchEvent(new dom.window.Event("submit", { bubbles: true, cancelable: true })); }),
    finish: (url: string) => act(async () => complete(snapshot(url))),
    broadcast: (url: string) => act(async () => broadcast(snapshot(url))),
  };
}

test("a navigation reply updates the page, not an address edited since submit", async (t) => {
  const view = await setup(t);
  await view.type("https://a.example/");
  await view.submit();
  await view.type("b.example");
  await view.broadcast("https://a.example/");
  await view.finish("https://a.example/");
  assert.equal(view.projected.at(-1), "https://a.example/");
  assert.equal(view.input.value, "b.example");
  await view.submit();
  assert.deepEqual(view.requests, ["https://a.example/", "https://b.example/"]);
  await view.finish("https://b.example/");
  assert.equal(view.input.value, "https://b.example/");
});

test("repeated form submission cannot bypass the disabled navigation button", async (t) => {
  const view = await setup(t);
  await view.type("a.example");
  await view.submit();
  await view.submit();
  assert.deepEqual(view.requests, ["https://a.example/"]);
  await view.finish("https://a.example/");
});
