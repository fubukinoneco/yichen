import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { test } from "node:test";
import { mockIPC, clearMocks } from "@tauri-apps/api/mocks";
import { act } from "react";
import { ConversationNativeAttachment } from "../src/ai/conversation-content.js";
import { ConversationText, conversationTextLinks } from "../src/ai/conversation-targets.js";
import { desktopSurfaceFullyOccluded } from "../src/components/browser/browser-window-view.js";
import { ChatBrowserWorkspace } from "../src/components/browser/chat-browser-workspace.js";
import { NativeConversationBrowser } from "../src/modules/conversation/native-conversation-browser.js";
import { conversationSessionKey, type ConversationSessionRef } from "../src/platform/conversation-session-runtime.js";

function required<T>(value: T | null | undefined): T {
  assert.ok(value !== null && value !== undefined);
  return value;
}

test("the Workbench browser owner releases its view on hide without closing the native page", async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://validation.invalid/" });
  const document = dom.window.document as Document;
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [key, value] of Object.entries({ window: dom.window, document, IS_REACT_ACT_ENVIRONMENT: true, isTauri: true })) {
    previous.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { value, writable: true, configurable: true });
  }
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(required(document.getElementById("root")));
  const actions: string[] = [];
  const session: ConversationSessionRef = { authority: "workbench", source_workspace_id: "local", conversation_id: "a".repeat(32) };
  mockIPC((native, input) => {
    assert.equal(native, "chat_browser_action");
    const { request } = input as { request: {
      command_id: string; command: string; trace: unknown; protocol_version: unknown;
      payload: { action: string; payload?: { page_id: string; action: { action: string; payload?: unknown } } };
    } };
    const { payload } = request;
    assert.equal(request.command, "browser.chat_action");
    const action = payload.payload?.action.action ?? payload.action;
    actions.push(action);
    if (payload.payload) assert.equal(payload.payload.page_id, "scoped-page");
    if (action === "create") assert.deepEqual(payload.payload?.action.payload, { view_key: conversationSessionKey(session) });
    const data = action === "open" ? { kind: "opened", page_id: "scoped-page" }
      : action === "close_page" ? { kind: "closed" } : {
        kind: "projection", used: 0, capacity: 5, created_id: null, view_keys: {},
        snapshot: { schema_version: 1, scope: "local_personal", instances: [], blocked_popups: [] },
      };
    return { command_id: request.command_id, trace: request.trace, protocol_version: request.protocol_version, outcome: { status: "succeeded", data } };
  }, { shouldMockEvents: true });
  const render = (visible: boolean) => act(async () => {
    root.render(<ChatBrowserWorkspace enabled>{({ renderBrowser }) => visible ? renderBrowser(session, true) : <span>隐藏浏览器</span>}</ChatBrowserWorkspace>);
  });
  try {
    await render(false);
    assert.equal(actions.length, 0);
    await render(true);
    await act(async () => required(document.querySelector<HTMLButtonElement>('button[aria-label="新建网页"]')).click());
    assert.ok(actions.includes("create"));
    await render(false);
    assert.equal(actions.includes("close_page"), false);
    await render(true);
    assert.equal(actions.filter((action) => action === "open").length, 1);
    await act(async () => { root.unmount(); await new Promise((resolve) => setImmediate(resolve)); });
    assert.equal(actions.filter((action) => action === "close_page").length, 1);
  } finally {
    clearMocks();
    dom.window.close();
    for (const [key, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
  }
});

test("Workbench-only browser bypasses the underlay fence but not a modal or context menu", () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM(`<div class="desktop-system" data-native-surface-blocked="true">
    <div class="desktop-underlay"><div id="underlay"></div></div>
    <section class="next-workbench"><div class="chat-browser-workspace"><div id="workbench"></div></div></section>
  </div>`);
  try {
    const doc = dom.window.document as Document;
    const desktop = required(doc.querySelector<HTMLElement>(".desktop-system"));
    const workbench = required(doc.getElementById("workbench"));
    assert.equal(desktopSurfaceFullyOccluded(required(doc.getElementById("underlay"))), true);
    assert.equal(desktopSurfaceFullyOccluded(workbench), false);
    const overlay = doc.createElement("div");
    overlay.dataset.nativeSurfaceOverlay = "true";
    desktop.append(overlay);
    assert.equal(desktopSurfaceFullyOccluded(workbench), true);
    overlay.remove();
    required(workbench.closest<HTMLElement>(".next-workbench")).dataset.workbenchOverlayOpen = "true";
    assert.equal(desktopSurfaceFullyOccluded(workbench), true);
  } finally { dom.window.close(); }
});

test("only explicit public-format HTTP(S) text links become desktop targets", () => {
  const nested = "https://example.com/a_(b(c))";
  const wrapped = "(" + nested + "). [参考](" + nested + ")。";
  assert.deepEqual(conversationTextLinks(wrapped).map(link => [link.url, wrapped.slice(link.start, link.end)]),
    [[nested, nested], [nested, "[参考](" + nested + ")"]]);
  const text = "你好 https://example.com/a_(b)，[网站](https://example.net/x). file:///C:/secret https://u:p@example.com/ http://YICHEN-MEDIA.localhost./ nohttps://example.com";
  assert.deepEqual(conversationTextLinks(text).map(({ label, url }) => ({ label, url })), [
    { label: "https://example.com/a_(b)", url: "https://example.com/a_(b)" },
    { label: "网站", url: "https://example.net/x" },
  ]);
});

test("ordinary native chat opens message targets in its inspector and exposes only scoped desktop actions", async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://validation.invalid/" });
  dom.window.HTMLDialogElement.prototype.showModal ??= function (this: HTMLDialogElement) { this.open = true; };
  dom.window.HTMLDialogElement.prototype.close ??= function (this: HTMLDialogElement) { this.open = false; };
  const document = dom.window.document as Document;
  const previous = new Map<string, PropertyDescriptor | undefined>();
  const copied: string[] = [];
  Object.defineProperty(dom.window.navigator, "clipboard", { value: { writeText: async (text: string) => { copied.push(text); } } });
  for (const [key, value] of Object.entries({ window: dom.window, document, IS_REACT_ACT_ENVIRONMENT: true, isTauri: true,
    navigator: dom.window.navigator })) {
    previous.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { value, writable: true, configurable: true });
  }
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(required(document.getElementById("root")));
  const calls: [string, unknown][] = [];
  const session = { authority: "native" as const, source_workspace_id: "local", conversation_id: "local-chat" };
  const target = { kind: "native" as const, id: "att_file", requestId: "request-a", name: "report.html" };
  const attachment = { attachmentId: target.id, transferId: "transfer-a", displayName: target.name,
    mediaKind: "file" as const, mimeType: "text/html", sizeBytes: 8, temporary: true, capabilities: ["save_as" as const] };
  const link = "https://example.com/report";
  const payload = { session, attachment_id: target.id, request_id: target.requestId };
  mockIPC((native, input) => {
    const { request } = input as { request: { command_id: string; trace: unknown; protocol_version: unknown; payload: unknown } };
    const wire = request.payload as { action?: string; payload?: { action?: { action: string; payload?: unknown } } };
    calls.push([native, wire]);
    const action = wire.payload?.action?.action ?? wire.action;
    const data = native === "beichen_conversation_attachment_read_text" ? { bytes_base64: "PGI+eDwvYj4=", truncated: false }
      : native !== "chat_browser_action" ? { performed: true }
      : action === "open_native_conversation" ? { kind: "opened", page_id: "native-page" }
      : action === "close_page" ? { kind: "closed" }
      : action === "document_offers" || action === "public_page_offers" ? { kind: action, offers: [] }
      : { kind: "projection", used: 0, capacity: 5, created_id: action === "create" ? "tab" : null,
        view_keys: { tab: conversationSessionKey(session) },
        snapshot: { schema_version: 1, scope: "local_personal", instances: [], blocked_popups: [] } };
    return { command_id: request.command_id, trace: request.trace, protocol_version: request.protocol_version, outcome: { status: "succeeded", data } };
  }, { shouldMockEvents: true });
  const click = (element: HTMLElement) => act(async () => element.click());
  const menuItems = () => [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')];
  const rightClick = (element: HTMLElement) => act(async () => {
    element.dispatchEvent(new dom.window.MouseEvent("contextmenu", { bubbles: true, cancelable: true, button: 2 }));
  });
  const file = () => required([...document.querySelectorAll<HTMLButtonElement>("button")].find((button) => button.textContent?.includes(target.name)));
  const render = (readonly = false, remote = false) => act(async () => {
    const children = <><p><ConversationText text={link} /></p><ConversationNativeAttachment target={target}
      attachment={{ ...attachment, capabilities: readonly ? ["local_borrowed_read_only"] : attachment.capabilities }} /></>;
    root.render(remote ? children : <NativeConversationBrowser session={session}>{children}</NativeConversationBrowser>);
  });
  try {
    await render();
    await click(file());
    const preview = required(document.querySelector('[data-view="files"] pre'));
    assert.equal(preview.textContent, "<b>x</b>");
    assert.equal(preview.querySelector("b"), null);
    assert.ok(calls.some(([command, sent]) => command === "beichen_conversation_attachment_read_text" && JSON.stringify(sent) === JSON.stringify(payload)));
    await rightClick(file());
    assert.deepEqual(menuItems().map((button) => button.textContent), ["复制文件", "用系统默认应用打开", "在资源管理器中显示"]);
    await click(required(menuItems()[0]));
    assert.deepEqual(calls.find(([command]) => command === "beichen_conversation_attachment_desktop")?.[1], { ...payload, action: "copy" });
    const anchor = required(document.querySelector<HTMLButtonElement>('[role="link"]'));
    await rightClick(anchor);
    assert.deepEqual(menuItems().map((button) => button.textContent), ["在右侧栏浏览器打开", "用系统默认浏览器打开", "复制网址"]);
    await click(required(menuItems()[2]));
    assert.deepEqual(copied, [link]);
    await rightClick(anchor);
    await click(required(menuItems()[1]));
    assert.deepEqual(calls.find(([command]) => command === "conversation_open_external_url")?.[1], { url: link });
    await click(anchor);
    assert.ok(document.querySelector('[data-view="browser"]'));
    assert.ok(calls.some(([command, sent]) => command === "chat_browser_action" && JSON.stringify(sent).includes(`"initial_url":"${link}"`)));
    await render(true);
    await rightClick(file());
    assert.equal(menuItems().length, 0);
    await render(false, true);
    assert.equal(document.querySelector('[role="link"]'), null);
    await rightClick(file());
    assert.equal(menuItems().length, 0);
  } finally {
    await act(async () => { root.unmount(); await new Promise((resolve) => setImmediate(resolve)); });
    clearMocks();
    dom.window.close();
    for (const [key, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
  }
});
