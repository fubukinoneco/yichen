import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { test } from "node:test";
import { act } from "react";
import { canAutoRevealChatDocument, ChatLocalDocument, type ChatDocumentBinding, type ChatDocumentController } from "../src/components/browser/chat-local-document.js";
import { parseChatDocumentOffers, parseChatPublicPageOffers } from "../src/platform/chat-browser-runtime.js";

const intent = "1".repeat(32);
const ready = { intent_id: intent, display_name: "report.html", status: "pending", browser_instance_id: null } as const;

test("an eligible preview can open an unused sidebar or the active browser, but does not take over another view", () => {
  assert.equal(canAutoRevealChatDocument(false, false), true);
  assert.equal(canAutoRevealChatDocument(true, false), false);
  assert.equal(canAutoRevealChatDocument(false, true), false);
  assert.equal(canAutoRevealChatDocument(false, false, true), false);
});

test("document offers admit only opaque scoped identifiers and names", () => {
  assert.deepEqual(parseChatDocumentOffers([ready]), [ready]);
  for (const rows of [[ready, ready], [{ ...ready, display_name: "../report.html" }],
    [{ ...ready, intent_id: "file:///report.html" }], [{ ...ready, status: "opened" }]]) {
    assert.throws(() => parseChatDocumentOffers(rows));
  }
});

test("public page offers contain only display origins and unique opaque identifiers", () => {
  const expected = { id: intent, origin: "https://example.com" };
  assert.deepEqual(parseChatPublicPageOffers([{ ...expected, url: "https://example.com/?private" }]), [expected]);
  for (const rows of [[expected, expected], [{ ...expected, id: "http://example.com" }],
    [{ ...expected, origin: "https://example.com?private" }], [{ ...expected, origin: "file:///report.html" }]]) {
    assert.throws(() => parseChatPublicPageOffers(rows));
  }
});

test("a public page offer never opens automatically and a lost receipt does not replay it", async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<div id='root'></div>", { url: "https://validation.invalid", pretendToBeVisual: true });
  dom.window.HTMLDialogElement.prototype.showModal = function (this: HTMLDialogElement) { this.open = true; };
  dom.window.HTMLDialogElement.prototype.close = function (this: HTMLDialogElement) { this.open = false; };
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [key, value] of Object.entries({ window: dom.window, document: dom.window.document, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { value, configurable: true });
  }
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(dom.window.document.getElementById("root")!);
  const invalidations = new Set<() => void>();
  const calls: unknown[] = [];
  const target = { authority: "native" } as const;
  const controller: ChatDocumentController = {
    read: async () => [], open: async () => assert.fail("not HTML"),
    subscribe: async (callback) => { invalidations.add(callback); callback(); return () => { invalidations.delete(callback); }; },
    publicPages: { subscribe: async (callback) => { invalidations.add(callback); callback(); return () => { invalidations.delete(callback); }; },
      read: async (request) => { assert.deepEqual(request, target); return [{ id: intent, origin: "https://example.com" }]; },
      open: async (...args) => { calls.push(args); throw new Error("lost acknowledgement"); } },
  };
  const binding: ChatDocumentBinding = { key: "current", target, active: true, canReveal: () => true,
    reveal: () => assert.fail("opening was not confirmed") };
  try {
    await act(async () => root.render(<ChatLocalDocument binding={binding} controller={controller} />));
    assert.deepEqual(calls, []);
    const doc: Document = dom.window.document;
    const byLabel = (label: string) => doc.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`);
    await act(async () => byLabel("网页交付（1）")?.click());
    await act(async () => byLabel("打开网页：https://example.com")?.click());
    assert.deepEqual(calls, [["current", target, intent]]);
    assert.match(dom.window.document.body.textContent, /未能确认网页打开/u);
    await act(async () => { for (const read of invalidations) read(); byLabel("打开网页：https://example.com")?.click(); });
    assert.equal(byLabel("打开网页：https://example.com")?.disabled, true);
    assert.equal(calls.length, 1);
  } finally {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [key, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
  }
});

test("one automatic open; missing acknowledgement only reads the scoped receipt", async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<div id='root'></div>", { url: "https://validation.invalid", pretendToBeVisual: true });
  dom.window.HTMLDialogElement.prototype.showModal = function (this: HTMLDialogElement) { this.open = true; };
  dom.window.HTMLDialogElement.prototype.close = function (this: HTMLDialogElement) { this.open = false; };
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [key, value] of Object.entries({ window: dom.window, document: dom.window.document, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { value, configurable: true });
  }
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(dom.window.document.getElementById("root")!);
  let reads = 0, opens = 0, reveals = 0;
  let invalidate: (() => void) | undefined;
  const controller: ChatDocumentController = {
    read: async () => { reads++; return [ready]; },
    open: async () => { opens++; throw new Error("lost acknowledgement"); },
    subscribe: async (callback) => { invalidate = callback; callback(); return () => { invalidate = undefined; }; },
  };
  const binding: ChatDocumentBinding = {
    key: "current", target: { authority: "native" }, active: true, canReveal: () => true, reveal: () => { reveals++; },
  };
  try {
    await act(async () => { root.render(<ChatLocalDocument binding={binding} controller={controller} />); });
    assert.equal(opens, 1);
    assert.equal(reveals, 0);
    const trigger = dom.window.document.querySelector('button[aria-haspopup="dialog"]') as HTMLButtonElement | null;
    assert.equal(trigger?.getAttribute("aria-label"), "HTML 交付物（1）");
    await act(async () => { trigger?.click(); });
    const button = dom.window.document.querySelector(".conversation-delivery-card") as HTMLButtonElement | null;
    assert.equal(button?.getAttribute("aria-label"), "读取report.html预览回执");
    const previousReads = reads;
    await act(async () => { button?.click(); invalidate?.(); });
    assert.ok(reads > previousReads);
    assert.equal(opens, 1);
    assert.match(dom.window.document.body.textContent, /未确认/u);
  } finally {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [key, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
  }
});
