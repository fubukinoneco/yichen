import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { act, useSyncExternalStore } from "react";
import { createRoot } from "react-dom/client";
import type { ExternalIndexV2Entry, ExternalIndexV2ListRequest } from "../../../.tmp/yichen-contracts/index.js";
import { standardTextDraftPort } from "../src/modules/multimedia/adapters/text-tool.js";
import type { MediaPort, MediaSnapshot, ResourceRef } from "../src/modules/multimedia/contracts.js";
import { createMultimediaModule } from "../src/modules/multimedia/module/index.js";
import { App } from "../src/modules/multimedia/ui/app.js";
import { createMultimediaResourceCatalog } from "../src/platform/multimedia-resource-catalog.js";
import type { ResourceManagerRuntimePort } from "../src/platform/resource-manager-runtime.js";

const { JSDOM } = createRequire(import.meta.url)("jsdom");

test("mounted external package browsing never plays folders and preserves media inspection, explicit playback and the instance", async () => {
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://preview.invalid/" });
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({ window: dom.window, document: dom.window.document,
    HTMLElement: dom.window.HTMLElement, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  }
  const doc = dom.window.document as Document;
  const requests: ExternalIndexV2ListRequest[] = [], uses: Array<{ ref: ResourceRef; instanceId: string }> = [];
  const nodes: HTMLVideoElement[] = [];
  let loads = 0;
  const entry = (id: number, parent: number | null): ExternalIndexV2Entry => ({
    module_id: "netmusic", module_resource_id: id, role: parent === null ? "package" : "item",
    resource_kind: parent === null ? "package" : "song", usage_pipeline: parent === null ? null : id === 11 ? "audio" : "video",
    parent_module_resource_id: parent, remote_provider: "qq", remote_id: String(id), canonical_url: null,
    mechanical_name: parent === null ? "Package 10" : `Child ${id}`, user_display_name: null, source_fields: {},
    source_content: { author: null, description: null }, user_content: { author: null, description: null, comments: null },
    effective_content: { author: "Artist", description: null, comments: null }, content_is_preview: false, cover_ref: null,
    remote_status: "ready", row_revision: 1, created_at_unix_ms: 1, updated_at_unix_ms: 1, knowledge_indexed: false,
  });
  const port: Pick<ResourceManagerRuntimePort, "load" | "externalV2Catalog" | "externalV2List"> = {
    load: async () => ({ scope: { scan_scope_id: "fixture-scope", root_display_name: "Fixture catalog", activated_at_unix_ms: 1, generation: 1 },
      resources: [], credential_read_pending: false, loaded_at_unix_ms: 1, database_published_at_unix_ms: null }),
    externalV2Catalog: async () => ({ modules: [{ module_id: "netmusic", display_name: "Network music",
      channels: [{ channel_id: "qq", display_name: "QQ" }], source_fields: [],
      resource_kinds: [{ resource_kind: "song", display_name: "Song", usage_pipeline: "audio" }] }] }),
    externalV2List: async request => {
      requests.push(request);
      return { entries: request.parent_module_resource_id === null ? [entry(10, null)] : [entry(11, 10), entry(12, 10)],
        has_more: false, next_after_module_resource_id: null, total_count: null, source_updated_at_unix_ms: null, module_status: [] };
    },
  };
  const catalog = createMultimediaResourceCatalog({ personId: "fixture-person", workspaceId: "fixture-workspace", isCurrent: () => true,
    runtime: port as ResourceManagerRuntimePort,
  });
  const module = createMultimediaModule({ text: standardTextDraftPort, resources: { async resolve(ref) {
    return { status: "available", resource: { ref, title: "Accepted player", revision: "accepted-1" },
      source: { kind: "bytes", bytes: new Uint8Array([1]), mimeType: "video/mp4" } };
  } }, createMedia(): MediaPort {
    const node = doc.createElement("video"); nodes.push(node);
    const listeners = new Set<(state: MediaSnapshot) => void>();
    let state: MediaSnapshot = { status: "idle", currentTime: 0, duration: null, volume: 1,
      muted: false, rate: 1, picture: "unknown", width: 0, height: 0, error: null };
    const update = (patch: Partial<MediaSnapshot>) => { state = { ...state, ...patch }; listeners.forEach(listener => listener({ ...state })); };
    return { async load() { loads++; update({ status: "ready", duration: 60, picture: "present", width: 960, height: 540 }); },
      async play() { update({ status: "playing" }); }, pause() { update({ status: "paused" }); }, seek(currentTime) { update({ currentTime }); },
      setVolume(volume) { update({ volume }); }, setMuted(muted) { update({ muted }); }, setRate(rate) { update({ rate }); },
      snapshot: () => ({ ...state }), subscribe(listener) { listeners.add(listener); return () => listeners.delete(listener); },
      attach(target, visible) { if (target && visible) target.append(node); else node.remove(); }, dispose() { node.remove(); listeners.clear(); },
    };
  } });
  function Host() {
    const view = useSyncExternalStore(catalog.subscribe, catalog.getSnapshot, catalog.getSnapshot);
    return <App module={module} catalog={view} onUseResource={async (ref, instanceId) => { uses.push({ ref, instanceId }); }} />;
  }
  const root = createRoot(doc.getElementById("root")!);
  const button = (label: string) => {
    const target = [...doc.querySelectorAll<HTMLButtonElement>("button")]
      .find(button => button.getAttribute("aria-label") === label && !button.closest("[hidden]"));
    assert.ok(target, `missing visible button ${label}`); return target;
  };
  const click = async (label: string) => { await act(async () => { button(label).click(); }); };
  try {
    await module.ready;
    const instanceId = module.snapshot().activeInstanceId;
    await module.playEntries(instanceId, [{ id: "accepted", ref: { kind: "preview", id: "accepted" }, title: "Accepted player", availability: "unchecked" }]);
    module.setNote(instanceId, "Unstored package draft"); module.seek(instanceId, 18);
    const original = module.snapshot().instances[0]!;
    await act(async () => { root.render(<Host />); });
    await click("资源目录");
    await act(async () => { [...doc.querySelectorAll<HTMLButtonElement>('.mm-catalog-sources button')]
      .find(button => button.textContent === "外部")!.click(); });
    assert.ok(button("打开资源包 Package 10"));
    assert.doesNotMatch(doc.querySelector(".mm-browser-list")!.textContent!, /暂无媒体资源/u);
    assert.equal(doc.querySelector('button[aria-label="播放 Package 10"]'), null);
    assert.equal(doc.querySelector('button[aria-label="查看 Package 10"]'), null);
    await click("打开资源包 Package 10");
    assert.equal(requests.at(-1)!.parent_module_resource_id, 10);
    assert.match(doc.querySelector('[aria-label="外部资源路径"]')!.textContent!, /Network music.*Package 10/u);
    assert.equal(doc.querySelector('[aria-label="外部资源路径"] [aria-current="page"]')?.textContent, "Package 10");
    assert.deepEqual(uses, []);
    assert.deepEqual(module.snapshot().instances[0], original, "opening a package cannot replace playback, its queue, progress or draft");
    await click("查看 Child 11");
    assert.equal(button("查看 Child 11").getAttribute("aria-pressed"), "true");
    assert.deepEqual(uses, []);
    assert.deepEqual(module.snapshot().instances[0], original);
    await click("返回上级目录");
    assert.equal(requests.at(-1)!.parent_module_resource_id, null);
    assert.ok(button("打开资源包 Package 10"));
    await click("打开资源包 Package 10");
    await click("返回外部目录");
    assert.equal(requests.at(-1)!.parent_module_resource_id, null);
    await click("打开资源包 Package 10");
    await click("播放 Child 11");
    assert.deepEqual(uses, [{ ref: { kind: "external", providerId: "netmusic", resourceId: "11" }, instanceId }]);
    assert.equal(doc.querySelector(".mm-player-projection")?.hasAttribute("hidden"), false);
    assert.equal(doc.querySelector("video"), nodes[0]);
    await click("资源目录");
    await act(async () => { button("查看 Child 12").dispatchEvent(new dom.window.MouseEvent("dblclick", { bubbles: true, detail: 2 })); });
    assert.deepEqual(uses[1], { ref: { kind: "external", providerId: "netmusic", resourceId: "12" }, instanceId });
    assert.equal(doc.querySelector("video"), nodes[0]);
    assert.equal(nodes.length, 1); assert.equal(loads, 1);
    assert.deepEqual(module.snapshot().instances[0], original, "the host use callback remains the only playback route");
  } finally {
    await act(async () => { root.unmount(); }); catalog.dispose(); module.dispose(); await module.flush(); dom.window.close();
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor); else Reflect.deleteProperty(globalThis, name);
    }
  }
});
