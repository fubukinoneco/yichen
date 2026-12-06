import assert from "node:assert/strict";
import test from "node:test";
import { emit } from "@tauri-apps/api/event";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";

import { createChatBrowserPageRuntime } from "../src/platform/chat-browser-runtime.js";
import { conversationSessionKey } from "../src/platform/conversation-session-runtime.js";

test("chat view release and confirmed page close use separate scoped actions", async () => {
  const names = ["window", "isTauri"] as const;
  const previous = names.map((name) => Object.getOwnPropertyDescriptor(globalThis, name));
  Object.defineProperty(globalThis, "window", { value: globalThis, configurable: true });
  Object.defineProperty(globalThis, "isTauri", { value: true, configurable: true });
  const actions: string[] = [];
  let used = 0;
  let closeFailures = 0;
  let finishSync: (() => void) | undefined;
  const id = "chat-browser-0123456789abcdef0123456789abcdef";
  const tool = `chat-browser-workbench-${"a".repeat(32)}`;
  const kept = `chat-browser-workbench-${"b".repeat(32)}`;
  mockIPC(async (name, input) => {
    assert.equal(name, "chat_browser_action");
    const { request } = input as { request: {
      command: string; command_id: string; protocol_version: unknown; trace: unknown;
      payload: { action: string; payload?: { page_id: string; action: { action: string; payload?: unknown } } };
    } };
    assert.equal(request.command, "browser.chat_action");
    const page = request.payload.payload;
    const action = page?.action.action ?? request.payload.action;
    actions.push(action);
    if (page) assert.equal(page.page_id, "native-page");
    let data: unknown;
    switch (action) {
      case "open":
        data = { kind: "opened", page_id: "native-page" };
        break;
      case "create":
        assert.deepEqual(page?.action.payload, { view_key: "session-one" });
        used++;
        // falls through
      case "snapshot":
        data = {
          kind: "projection", used, capacity: 5, view_keys: { [id]: "session-one" },
          created_id: action === "create" ? id : null,
          snapshot: { schema_version: 1, scope: "local_personal", instances: [], blocked_popups: [] },
        };
        break;
      case "keep_ready_page":
        assert.deepEqual(page?.action.payload, { browser_instance_id: tool });
        data = { kind: "projection", used, capacity: 5, view_keys: { [kept]: "session-one" },
          created_id: kept, retained_page_ids: [kept],
          snapshot: { schema_version: 1, scope: "local_personal", instances: [], blocked_popups: [] } };
        break;
      case "sync_surface":
        await new Promise<void>((resolve) => { finishSync = resolve; });
        // falls through
      case "release_surface":
        data = { kind: "surface", result: { browser_instance_id: id, attached: false, visible: false, execution_state: "unloaded" } };
        break;
      case "close_page":
        if (closeFailures++ === 0) throw "browser.surface_close_unconfirmed";
        used = 0;
        data = { kind: "closed" };
        break;
      default:
        assert.fail(action);
    }
    return { protocol_version: request.protocol_version, command_id: request.command_id, trace: request.trace, outcome: { status: "succeeded", data } };
  }, { shouldMockEvents: true });
  try {
    const page = createChatBrowserPageRuntime();
    assert.equal((await page.create("session-one")).created_id, id);
    await assert.rejects(page.keepReadyPage(id), /Invalid tool browser tab/u);
    assert.equal((await page.keepReadyPage(tool)).created_id, kept);
    assert.equal(actions.filter((action) => action === "keep_ready_page").length, 1);
    assert.equal(page.surface.restore, undefined);
    const nextTick = () => new Promise<void>((resolve) => setImmediate(resolve));
    let projections = 0;
    const stop = await page.subscribe(() => { projections++; });
    let offerInvalidations = 0;
    const stopOffers = await page.subscribePublicPageOffers(() => { offerInvalidations++; });
    await nextTick();
    const before = projections;
    await emit("browser:runtime-changed", {});
    await nextTick();
    assert.equal(projections, before);
    await emit("chat-browser:changed");
    await nextTick();
    assert.equal(projections, before + 1);
    assert.equal(offerInvalidations, 1, "ordinary browser changes do not reload pending offers");
    await emit("chat-browser:public-offers-changed");
    assert.equal(offerInvalidations, 2);
    assert.equal(projections, before + 1, "an offer does not reload the browser surface");
    stopOffers();
    stop();

    const pendingSync = page.surface.syncSurface(id, "visible-session", { x: 0, y: 0, width: 200, height: 100 }, 100, true, []);
    const pendingHide = page.surface.releaseSurface(id, "visible-session");
    await nextTick();
    assert.equal(actions.at(-1), "sync_surface", "hide waits behind an in-flight sync");
    finishSync?.();
    await Promise.all([pendingSync, pendingHide]);
    assert.equal(actions.at(-1), "release_surface");
    assert.equal((await page.projection()).used, 1, "hide does not release the tab");
    await assert.rejects(page.closePage(), { code: "browser.surface_close_unconfirmed" });
    assert.equal(used, 1);
    await page.closePage();
    assert.equal(used, 0);
    assert.deepEqual(actions.slice(-2), ["close_page", "close_page"]);
  } finally {
    clearMocks();
    names.forEach((name, index) => {
      const descriptor = previous[index];
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    });
  }
});

test("the native page binds exact authenticated SessionRef and never falls back to an unscoped page", async () => {
  const names = ["window", "isTauri"] as const;
  const previous = names.map((name) => Object.getOwnPropertyDescriptor(globalThis, name));
  Object.defineProperty(globalThis, "window", { value: globalThis, configurable: true });
  Object.defineProperty(globalThis, "isTauri", { value: true, configurable: true });
  const session = { authority: "native", source_workspace_id: "a".repeat(32), conversation_id: "202611130250-1" } as const;
  const key = conversationSessionKey(session);
  const calls: unknown[] = [];
  let denyOpen = true;
  mockIPC((name, input) => {
    assert.equal(name, "chat_browser_action");
    const { request } = input as { request: {
      command: string; command_id: string; protocol_version: unknown; trace: unknown;
      payload: { action: "open_native_conversation"; payload: { session: unknown } } |
        { action: "page"; payload: { page_id: string; action: { action: string; payload?: unknown } } };
    } };
    assert.equal(request.command, "browser.chat_action");
    calls.push(request.payload);
    if (request.payload.action === "open_native_conversation" && denyOpen) throw "browser.chat_session_invalid";
    const data = request.payload.action === "open_native_conversation" ? { kind: "opened", page_id: "bound-page" }
      : request.payload.payload.action.action === "close_page" ? { kind: "closed" }
        : { kind: "projection", used: 1, capacity: 1, created_id: null, view_keys: {},
          snapshot: { schema_version: 1, scope: "local_personal", instances: [], blocked_popups: [] } };
    return { protocol_version: request.protocol_version, command_id: request.command_id, trace: request.trace,
      outcome: { status: "succeeded", data } };
  });
  try {
    const page = createChatBrowserPageRuntime(session);
    await assert.rejects(page.create(conversationSessionKey({ ...session, conversation_id: "202611130300-1" })), /scope mismatch/u);
    await assert.rejects(page.projection(), { code: "browser.chat_session_invalid" });
    assert.deepEqual(calls, [{ action: "open_native_conversation", payload: { session } }]);
    denyOpen = false;
    await page.projection();
    await page.create(key);
    await page.closePage();
    assert.deepEqual(calls.slice(1), [
      { action: "open_native_conversation", payload: { session } },
      { action: "page", payload: { page_id: "bound-page", action: { action: "snapshot" } } },
      { action: "page", payload: { page_id: "bound-page", action: { action: "create", payload: { view_key: key } } } },
      { action: "page", payload: { page_id: "bound-page", action: { action: "close_page" } } },
    ]);
  } finally {
    clearMocks();
    names.forEach((name, index) => {
      const descriptor = previous[index];
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    });
  }
});
