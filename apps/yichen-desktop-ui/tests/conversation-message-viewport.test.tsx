import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { act } from "react";
import { createRoot } from "react-dom/client";
import {
  ConversationMessageViewport,
  useConversationMessageScroll,
} from "../src/modules/conversation/conversation-message-viewport.js";

test("shared message viewport follows the live end, preserves history, and resets for another conversation", async (t) => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM('<div id="root"></div>');
  const document: Document = dom.window.document;
  const observers = new Set<() => void>();
  const globals = {
    window: dom.window, document, IS_REACT_ACT_ENVIRONMENT: true,
    ResizeObserver: class {
      constructor(private readonly callback: () => void) { observers.add(callback); }
      observe() {}
      disconnect() { observers.delete(this.callback); }
    },
  };
  const previous = Object.keys(globals).map((key) => [key, Object.getOwnPropertyDescriptor(globalThis, key)] as const);
  for (const [key, value] of Object.entries(globals)) Object.defineProperty(globalThis, key, { configurable: true, value });

  let contentHeight = 500;
  let scrollTop = 0;
  const viewHeight = 100;
  Object.defineProperties(dom.window.HTMLElement.prototype, {
    clientHeight: { get: () => viewHeight },
    scrollHeight: { get: () => contentHeight },
    scrollTop: {
      get: () => scrollTop,
      set: (top: number) => { scrollTop = Math.max(0, Math.min(top, contentHeight - viewHeight)); },
    },
    getBoundingClientRect: { value: function (this: HTMLElement) {
      const isRow = this.matches("article");
      const index = Array.from(this.parentElement?.children ?? []).indexOf(this);
      return new dom.window.DOMRect(0, isRow ? index * 80 - scrollTop : 0, 300, isRow ? 80 : viewHeight);
    } },
  });
  const rootElement = document.getElementById("root");
  assert.ok(rootElement);
  const root = createRoot(rootElement);
  t.after(async () => {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [key, descriptor] of previous) {
      if (descriptor === undefined) Reflect.deleteProperty(globalThis, key);
      else Object.defineProperty(globalThis, key, descriptor);
    }
  });

  let follow = () => {};
  let prepend = () => {};
  let latestReads = 0;
  function Fixture({ scope, rows, earlier }: { scope: string; rows: string[]; earlier: boolean }) {
    const scroll = useConversationMessageScroll(scope, rows, earlier);
    follow = scroll.followLatest;
    prepend = scroll.anchorPrepend;
    return <ConversationMessageViewport scroll={scroll} label={scope} onLoadLatest={earlier ? () => { latestReads += 1; } : undefined}>
      {rows.map((id) => <article className="conversation-module__message" key={id}>{id}</article>)}
    </ConversationMessageViewport>;
  }
  const render = (scope: string, rows: string[], earlier = false) => root.render(<Fixture scope={scope} rows={rows} earlier={earlier} />);
  const viewport = () => document.querySelector<HTMLDivElement>(".conversation-module__messages")!;
  const latest = () => document.querySelector<HTMLButtonElement>(".conversation-module__latest");
  const readAt = (top: number) => act(async () => {
    viewport().scrollTop = top;
    viewport().dispatchEvent(new dom.window.Event("scroll"));
  });
  const resize = (height: number) => act(async () => {
    contentHeight = height;
    for (const notify of observers) notify();
  });

  await act(async () => render("Personal A", ["a", "b"]));
  assert.equal(viewport().scrollTop, 400, "cold open goes to the tail");
  await act(async () => { contentHeight = 550; render("Personal A", ["a", "newer"]); });
  assert.equal(viewport().scrollTop, 450, "a same-length refresh follows");
  await resize(620);
  assert.equal(viewport().scrollTop, 520, "late image height follows without another message");

  await readAt(60);
  await act(async () => { contentHeight = 700; render("Personal A", ["a", "newer", "incoming"]); });
  await resize(740);
  assert.equal(viewport().scrollTop, 60, "incoming messages and resize do not move a history reader");
  await act(async () => latest()?.click());
  assert.equal(viewport().scrollTop, 640, "jump is available without loading an older page");
  assert.equal(latest(), null);

  await readAt(60);
  await readAt(640);
  assert.equal(latest(), null, "manually reaching the real tail resumes following without the jump control");
  await resize(760);
  assert.equal(viewport().scrollTop, 660, "late content remains reachable after the user scrolls down");

  await readAt(60);
  await act(async () => { prepend(); contentHeight = 880; render("Personal A", ["older", "a", "newer", "incoming"], true); });
  assert.equal(viewport().scrollTop, 140, "prepend preserves the retained row, not the total height delta");
  await act(async () => latest()?.click());
  assert.equal(latestReads, 1, "explicitly paged history uses the authoritative latest reload");

  await act(async () => { follow(); contentHeight = 940; render("Personal A", ["a", "newer", "incoming", "own"]); });
  assert.equal(viewport().scrollTop, 840, "the accepted own message returns to the tail");
  await readAt(70);
  await act(async () => { contentHeight = 560; render("Server B", ["different"]); });
  assert.equal(viewport().scrollTop, 460, "a different conversation does not inherit an old position");
  assert.equal(latest(), null);
});
