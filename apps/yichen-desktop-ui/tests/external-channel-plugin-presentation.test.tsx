import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { test } from "node:test";
import { act, useRef } from "react";
import { useExternalChannelPluginPresentation } from "../src/components/settings/beichen/external-channel-plugins.js";
import type { InteractivePlugin, InteractivePluginRuntime } from "../src/platform/interactive-plugin-runtime.js";

const origin = "http://127.0.0.1:5554";
const reference = { plugin_id: "fixture.channel", package_digest: "a".repeat(64), page_id: "controls" };
const plugin: InteractivePlugin = {
  ...reference, version: "1", display_name: "频道插件", description: "", enabled: true,
  has_page: true, has_interactive_page: true, skill_count: 0, conversation_contribution_count: 0,
  tool_package_count: 0, mcp_count: 0, tool_packages_state: "not_declared", mcp_state: "not_declared",
  effective_state: "available", effective_reason: null,
  pages: [{ page_id: reference.page_id, slot: "external_channel_control", name: "频道设置",
    required_features: [], dependency_ids: [], presentation_kind: "declarative",
    effective_state: "available", effective_reason: null }],
};
function Shell({ runtime, scope }: { runtime: InteractivePluginRuntime; scope: string }) {
  const frame = useRef<HTMLIFrameElement>(null);
  const { dialog } = useExternalChannelPluginPresentation(frame, origin, scope, runtime);
  return <><iframe title="外部渠道" ref={frame} />{dialog}</>;
}

test("the channel iframe receives only metadata and a current scoped open intent rechecks, opens and revokes a local page", async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const { window } = new JSDOM("<div id='root'></div>", { url: "https://local.invalid" });
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({ window, document: window.document, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  }
  window.HTMLDialogElement.prototype.showModal = function () { this.open = true; };
  window.HTMLDialogElement.prototype.close = function () { this.open = false; };
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(window.document.getElementById("root"));
  let enabled = true, reads = 0, opened = 0, listener: (() => void) | undefined;
  const closed: string[] = [];
  const runtime: InteractivePluginRuntime = {
    catalog: async () => { reads++; return { revision: 1, can_manage: true, cleanup_pending: false, plugins: enabled ? [plugin] : [] }; },
    subscribeCatalog: (callback) => { listener = callback; return () => { listener = undefined; }; },
    preview: async () => { throw new Error("not a presentation action"); },
    mutate: async () => { throw new Error("not a presentation action"); },
    page: async () => { throw new Error("not a static page"); },
    selection: async () => ({ revision: 0, plugin_ids: [] }),
    interactive: {
      open: async (selected, pageId) => {
        assert.equal(selected.plugin_id, reference.plugin_id);
        assert.equal(pageId, reference.page_id);
        opened++;
        return { ...reference, instance_id: "c".repeat(32), revision: 0, records: [],
          page: { schema_id: "yichen.llm_workbench.plugin-page.v1", title: "本地受控页面", description: "",
            allow_conversation_context: false, collections: [{ id: "notes", title: "记录", item_label: "记录",
              fields: [{ id: "name", label: "名称", kind: "text", required: true, options: [] }] }] } };
      },
      close: async (id) => { closed.push(id); },
      update: async () => { throw new Error("not an iframe action"); },
      session: async () => { throw new Error("not a conversation page"); },
    },
  };
  try {
    await act(async () => root.render(<Shell runtime={runtime} scope="owner-a" />));
    const frame = window.document.querySelector("iframe");
    const child = frame.contentWindow;
    const responses: Record<string, unknown>[] = [];
    child.postMessage = (value: Record<string, unknown>, target: string) => {
      assert.equal(target, origin);
      responses.push(value);
    };
    await act(async () => frame.dispatchEvent(new window.Event("load")));
    const nonce = responses[0]?.nonce;
    assert.ok(typeof nonce === "string");
    const send = async (kind: string, fields = {}, selectionNonce = nonce, eventOrigin = origin, source = child) => {
      await act(async () => window.dispatchEvent(new window.MessageEvent("message", { source, origin: eventOrigin,
        data: { source: "yichen.beichen.channel_plugin_presentation", version: 1, nonce: selectionNonce, kind, ...fields } })));
    };
    const hello = async (fields = {}, eventOrigin = origin, source = child) => {
      await act(async () => window.dispatchEvent(new window.MessageEvent("message", { source, origin: eventOrigin,
        data: { source: "yichen.beichen.channel_plugin_presentation", version: 1, kind: "hello", ...fields } })));
    };
    await hello({ nonce });
    await hello({}, "http://127.0.0.1:5555");
    await hello({}, origin, window);
    assert.equal(responses.length, 1);
    await hello();
    assert.deepEqual(responses, [responses[0], responses[0]]);
    await send("catalog", {}, "wrong nonce");
    await send("catalog", {}, nonce, "http://127.0.0.1:5555");
    await send("catalog", {}, nonce, origin, window);
    assert.equal(reads, 0);
    await send("catalog");
    assert.deepEqual(responses.at(-1)?.pages, [{ ...reference, label: "频道插件 · 频道设置" }]);
    enabled = false;
    await act(async () => window.dispatchEvent(new window.Event("focus")));
    assert.deepEqual(responses.at(-1)?.pages, []);
    await send("open", reference);
    assert.equal(opened, 0);
    enabled = true;
    await act(async () => window.dispatchEvent(new window.Event("focus")));
    assert.deepEqual(responses.at(-1)?.pages, [{ ...reference, label: "频道插件 · 频道设置" }]);
    await send("open", { ...reference, added_permission: true });
    await send("open", { ...reference, page_id: "official" });
    await send("update", reference);
    assert.equal(opened, 0);
    await send("open", reference);
    assert.equal(reads, 4);
    assert.equal(opened, 1);
    assert.match(window.document.querySelector("dialog")?.textContent ?? "", /本地受控页面/u);
    await hello();
    assert.deepEqual(responses.at(-1), responses[0]);
    assert.equal(reads, 4);
    assert.equal(opened, 1);
    assert.match(window.document.querySelector("dialog")?.textContent ?? "", /本地受控页面/u);
    await act(async () => { enabled = false; listener?.(); });
    assert.match(window.document.querySelector("dialog")?.textContent ?? "", /已停用/u);
    assert.deepEqual(closed, ["c".repeat(32)]);
    await act(async () => root.render(<Shell runtime={runtime} scope="owner-b" />));
    assert.equal(window.document.querySelector("dialog"), null);
    await send("open", reference);
    assert.equal(opened, 1);
  } finally {
    await act(async () => root.unmount());
    window.close();
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
  }
});
