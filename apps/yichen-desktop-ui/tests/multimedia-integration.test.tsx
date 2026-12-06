import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import test from "node:test";
import { act } from "react";
import { createRoot } from "react-dom/client";
import { App } from "../src/modules/multimedia/ui/app.js";
import { createMultimediaModule } from "../src/modules/multimedia/module/index.js";
import { standardTextDraftPort } from "../src/modules/multimedia/adapters/text-tool.js";
import { RESERVED_MESSAGE, type MediaPort, type MediaSnapshot, type PlaylistEntry, type ResourceInfo } from "../src/modules/multimedia/contracts.js";
import type { MultimediaResourceDetail, MultimediaResourceDetailsPort } from "../src/modules/multimedia/resource-details.js";

const { JSDOM } = createRequire(import.meta.url)("jsdom");

test("mounted UI keeps one media node and text buffer across four views and navigation", async () => {
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://preview.invalid/" });
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({ window: dom.window, document: dom.window.document,
    HTMLElement: dom.window.HTMLElement, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  }
  const doc = dom.window.document as Document;
  let loads = 0;
  let disposals = 0;
  const nodes: HTMLVideoElement[] = [];
  const createMedia = (): MediaPort => {
    const node = doc.createElement("video");
    nodes.push(node);
    const listeners = new Set<(snapshot: MediaSnapshot) => void>();
    let state: MediaSnapshot = { status: "idle", currentTime: 0, duration: null, volume: 1,
      muted: false, rate: 1, picture: "unknown", width: 0, height: 0, error: null };
    const update = (patch: Partial<MediaSnapshot>) => { state = { ...state, ...patch }; listeners.forEach(fn => fn({ ...state })); };
    return {
      async load() { loads += 1; update({ status: "ready", duration: 60, picture: "present", width: 720, height: 1280 }); },
      async play() { update({ status: "playing" }); },
      pause() { update({ status: "paused" }); },
      seek(currentTime) { update({ currentTime }); },
      setVolume(volume) { update({ volume }); }, setMuted(muted) { update({ muted }); }, setRate(rate) { update({ rate }); },
      snapshot: () => ({ ...state }), subscribe(listener) { listeners.add(listener); return () => listeners.delete(listener); },
      attach(target, visible) { if (target && visible) target.append(node); else node.remove(); },
      dispose() { disposals += 1; node.remove(); listeners.clear(); },
    };
  };
  const entry: PlaylistEntry = { id: "entry", ref: { kind: "preview", id: "portrait" }, title: "Portrait", availability: "unchecked" };
  const usedResources: Array<{ ref: unknown; instanceId: string }> = [];
  const module = createMultimediaModule({ createMedia, text: standardTextDraftPort, resources: {
    async resolve(ref) { return { status: "available", resource: { ref, title: ref.kind === "local" ? "Local track" : "Portrait", revision: "1" },
      source: { kind: "bytes", bytes: new Uint8Array([1]), mimeType: "video/mp4" } }; },
  } });
  const root = createRoot(doc.getElementById("root")!);
  const click = async (label: string) => {
    const button = doc.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`);
    assert.ok(button, `missing button ${label}`);
    await act(async () => { button.click(); });
  };
  try {
    await module.ready;
    const id = module.snapshot().activeInstanceId;
    await act(async () => { root.render(<App module={module} previewEntries={[entry]} onOpenFiles={() => module.reserve()}
      onUseResource={async (ref, instanceId) => { usedResources.push({ ref, instanceId }); }} />); });
    await act(async () => { await module.playEntries(id, [entry]); module.setNote(id, "Unstored draft"); module.seek(id, 12); });
    const original = nodes[0]!;
    assert.equal(doc.querySelector("video"), original);
    for (const label of ["小窗显示", "音频显示", "学习显示", "整页显示"]) {
      await click(label);
      const current = module.snapshot().instances[0]!;
      assert.equal(current.note, "Unstored draft");
      assert.equal(current.media.currentTime, 12);
      assert.equal(current.media.status, "playing");
      if (label === "音频显示") assert.equal(doc.querySelector("video"), null);
      else assert.equal(doc.querySelector("video"), original);
    }
    await click("资源目录");
    assert.ok(doc.body.textContent?.includes("资源服务尚未接入"));
    assert.equal(module.snapshot().instances[0]!.media.status, "playing");
    await click("返回播放器");
    assert.equal(doc.querySelector("video"), original);
    assert.equal(loads, 1);
    assert.equal(disposals, 0);
    let playlistId = "";
    await act(async () => {
      playlistId = module.createPlaylist("Accepted queue")!;
      module.addToPlaylist(playlistId, [entry, { ...entry, id: "second", ref: { kind: "preview", id: "second" } },
        { ...entry, id: "third", ref: { kind: "preview", id: "third" } }]);
      await module.playPlaylist(id, playlistId);
    });
    const originalQueue = module.snapshot().instances[0]!.queue;
    await act(async () => {
      module.moveQueueEntry(id, originalQueue[2]!.id, -1);
      module.deletePlaylist(playlistId);
      doc.querySelector<HTMLButtonElement>('[role="tab"][id$="-tab-queue"]')!.click();
    });
    const acceptedOrder = module.snapshot().instances[0]!.queue.map(item => item.id);
    const queueRows = doc.querySelectorAll<HTMLButtonElement>(".mm-control-content .mm-entry-name");
    assert.equal(queueRows.length, 3);
    await act(async () => { queueRows[1]!.click(); });
    assert.deepEqual(module.snapshot().instances[0]!.queue.map(item => item.id), acceptedOrder);
    assert.equal(module.snapshot().instances[0]!.currentEntryId, acceptedOrder[1]!);
    assert.equal(module.snapshot().instances[0]!.context?.id, playlistId);
    const local: PlaylistEntry = { id: "local", ref: { kind: "local", resourceId: "package", itemId: "audio" },
      title: "Local track", availability: "unchecked" };
    let recentSource = "";
    await act(async () => {
      recentSource = module.createPlaylist("Recent source")!;
      module.addToPlaylist(recentSource, [local, { ...local, id: "local-next", ref: { kind: "local", resourceId: "package", itemId: "next" } }]);
      await module.playPlaylist(id, recentSource);
      module.movePlaylistEntry(recentSource, module.snapshot().playlists.find(item => item.id === recentSource)!.entries[1]!.id, -1);
    });
    const freshSourceOrder = module.snapshot().playlists.find(item => item.id === recentSource)!.entries.map(item => item.id);
    const beforeRecent = loads;
    await click("最近播放");
    await click("播放 Local track");
    assert.equal(loads, beforeRecent + 1, "recent source playlists must resolve again instead of reusing an old URL");
    assert.deepEqual(module.snapshot().instances[0]!.queue.map(item => item.id), freshSourceOrder);
    assert.equal(module.snapshot().instances[0]!.context?.id, recentSource);
    assert.deepEqual(usedResources, []);
    await act(async () => { module.deletePlaylist(recentSource); });
    await click("最近播放");
    await click("播放 Local track");
    assert.deepEqual(usedResources, [{ ref: local.ref, instanceId: id }], "missing source falls back through the original resource-use entry");
    assert.equal(loads, beforeRecent + 1, "the UI may not synthesize a parent directory or bypass its host pipeline");
    await act(async () => { module.reserve(); });
    assert.ok(doc.body.textContent?.includes(RESERVED_MESSAGE));
    for (let index = 0; index < 4; index += 1) await click("新建多媒体实例");
    assert.equal(module.snapshot().instances.length, 5);
    assert.equal(doc.querySelector<HTMLButtonElement>('button[aria-label="新建多媒体实例"]')?.disabled, true);
    await act(async () => { assert.equal(module.createInstance(), null); });
    assert.equal(nodes.length, 5);
    await act(async () => { module.selectInstance(id); });
    assert.equal(doc.querySelector("video"), original);
    await act(async () => { root.unmount(); });
    assert.equal(disposals, 0, "unmounting a view must not destroy its module session");
    module.dispose();
    assert.equal(disposals, 5);
  } finally {
    await act(async () => { root.unmount(); });
    module.dispose();
    dom.window.close();
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
  }
});

function detailFor(resource: ResourceInfo): MultimediaResourceDetail {
  return { ref: resource.ref, sourceRevision: resource.revision, metadataRevision: "credential-1", source: "Fixture credential",
    updatedAt: 1, fields: [{ key: "Approved field", stage: "fixture", values: [`approved metadata ${resource.title}`], provenance: [] }],
    comments: [], commentsError: null, canReveal: true };
}

async function inspectionHarness(load?: MultimediaResourceDetailsPort["load"]) {
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://preview.invalid/" });
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({ window: dom.window, document: dom.window.document,
    HTMLElement: dom.window.HTMLElement, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  }
  const doc = dom.window.document as Document;
  const calls = { resolves: 0, loads: 0, plays: 0, details: [] as ResourceInfo[], reveals: 0, uses: [] as string[] };
  const nodes = new Map<string, HTMLVideoElement>();
  const entries: PlaylistEntry[] = ["A", "B", "C"].map(title => ({ id: title.toLowerCase(),
    ref: { kind: "local", resourceId: "package", itemId: title.toLowerCase() }, title,
    resourceRevision: `catalog-record-${title}`, availability: "unchecked" }));
  const module = createMultimediaModule({ initialPlaylists: [{ id: "library", name: "Library", entries }], text: standardTextDraftPort,
    createMedia(id): MediaPort {
      const node = doc.createElement("video"); nodes.set(id, node);
      const listeners = new Set<(snapshot: MediaSnapshot) => void>();
      let state: MediaSnapshot = { status: "idle", currentTime: 0, duration: null, volume: 1,
        muted: false, rate: 1, picture: "unknown", width: 0, height: 0, error: null };
      const update = (patch: Partial<MediaSnapshot>) => { state = { ...state, ...patch }; listeners.forEach(listener => listener({ ...state })); };
      return {
        async load() { calls.loads++; update({ status: "ready", currentTime: 0, duration: 60, picture: "present", width: 720, height: 1280 }); },
        async play() { calls.plays++; update({ status: "playing" }); }, pause() { update({ status: "paused" }); },
        seek(currentTime) { update({ currentTime }); }, setVolume(volume) { update({ volume }); },
        setMuted(muted) { update({ muted }); }, setRate(rate) { update({ rate }); },
        snapshot: () => ({ ...state }), subscribe(listener) { listeners.add(listener); return () => listeners.delete(listener); },
        attach(target, visible) { if (target && visible) target.append(node); else node.remove(); },
        dispose() { node.remove(); listeners.clear(); },
      };
    }, resources: { async resolve(ref) {
      calls.resolves++;
      const title = entries.find(entry => JSON.stringify(entry.ref) === JSON.stringify(ref))!.title;
      return { status: "available", resource: { ref, title, revision: `accepted-source-${title}`,
        mimeType: "video/mp4", location: `accepted-location-${title}` },
        source: { kind: "bytes", bytes: new Uint8Array([1]), mimeType: "video/mp4" } };
    } },
  });
  await module.ready;
  const first = module.snapshot().activeInstanceId;
  await module.playPlaylist(first, "library", "b");
  await module.playPlaylist(first, "library", "a");
  module.seek(first, 18); module.setNote(first, "Unstored inspection draft");
  const second = module.createInstance()!;
  await module.playPlaylist(second, "library", "c");
  module.selectInstance(first);
  const root = createRoot(doc.getElementById("root")!);
  await act(async () => { root.render(<App module={module} catalog={{ entries, loading: false, message: null }}
    resourceDetails={{ async load(resource, signal) { calls.details.push(resource); return load ? load(resource, signal) : detailFor(resource); },
      async reveal() { calls.reveals++; } }}
    onUseResource={async (ref, instanceId) => {
      const entry = entries.find(entry => JSON.stringify(entry.ref) === JSON.stringify(ref))!;
      calls.uses.push(entry.id);
      await module.playResourceQueue(instanceId, { entries, startEntryId: entry.id,
        context: { kind: "folder", id: "catalog", name: "Fixture catalog" } });
    }} />); });
  const button = (label: string) => {
    const found = [...doc.querySelectorAll<HTMLButtonElement>("button")]
      .find(button => button.getAttribute("aria-label") === label && !button.closest("[hidden]"));
    assert.ok(found, `missing visible button ${label}`); return found;
  };
  const click = async (label: string) => {
    const target = button(label);
    await act(async () => { target.focus(); target.click(); });
  };
  const doubleClick = async (label: string) => {
    const target = button(label);
    await act(async () => {
      target.focus();
      target.dispatchEvent(new dom.window.MouseEvent("click", { bubbles: true, detail: 1 }));
      target.dispatchEvent(new dom.window.MouseEvent("click", { bubbles: true, detail: 2 }));
      target.dispatchEvent(new dom.window.MouseEvent("dblclick", { bubbles: true, detail: 2 }));
    });
  };
  const current = (id = first) => module.snapshot().instances.find(instance => instance.id === id)!;
  const openPlaylist = async () => {
    await click("我的歌单");
    await act(async () => { doc.querySelector<HTMLButtonElement>(".mm-playlist-name")!.click(); });
  };
  return { doc, dom, module, calls, nodes, first, second, button, click, doubleClick, current, openPlaylist,
    async close() {
      await act(async () => { root.unmount(); }); module.dispose(); await module.flush(); dom.window.close();
      for (const [name, descriptor] of previous) {
        if (descriptor) Object.defineProperty(globalThis, name, descriptor); else Reflect.deleteProperty(globalThis, name);
      }
    },
  };
}

test("mounted resource, playlist and recent inspection leaves the accepted player alone until double-click or Play", async () => {
  const h = await inspectionHarness();
  try {
    const initial = h.current(), initialCalls = { resolves: h.calls.resolves, loads: h.calls.loads, plays: h.calls.plays };
    await h.click("资源目录");
    await h.click("查看 B");
    assert.equal(h.button("查看 B").getAttribute("aria-pressed"), "true");
    assert.equal(h.button("查看 B").type, "button"); assert.equal(h.button("查看 B").tabIndex, 0);
    assert.equal(h.doc.activeElement, h.button("查看 B"), "selection remains a keyboard-focusable native action");
    assert.equal(h.doc.querySelector(".mm-inspector h2")?.textContent, "B");
    assert.equal(h.doc.querySelector(".mm-current-copy h2")?.textContent, "A", "playing and inspected objects remain distinct");
    assert.deepEqual(h.current(), initial);
    assert.deepEqual({ resolves: h.calls.resolves, loads: h.calls.loads, plays: h.calls.plays }, initialCalls);
    assert.equal(h.calls.details.length, 0); assert.equal(h.calls.reveals, 0);
    await h.click("查看选中资源信息");
    const details = h.doc.querySelector('[aria-label="选中资源信息"]')!;
    assert.match(details.textContent!, /B|正式资料暂不可用/u);
    assert.doesNotMatch(details.textContent!, /accepted-source-A|accepted-location-A|1280|Approved field/u);
    assert.equal(h.calls.details.length, 0, "a remembered playlist revision cannot authorize a new source read");
    assert.equal(h.doc.activeElement, h.button("返回资源目录"));
    await h.click("返回资源目录");
    await act(async () => { h.module.setMode(h.first, "compact"); });
    assert.equal(h.doc.querySelector(".mm-resource-sidebar"), null);
    const info = h.button("查看 B 信息");
    await h.click("查看 B 信息");
    assert.ok(h.doc.querySelector('[aria-label="选中资源信息"]'), "narrow/compact lists retain an info path without the sidebar");
    await h.click("返回资源目录");
    assert.equal(h.doc.activeElement, info, "returning from details restores the list action's keyboard focus");
    assert.equal(h.button("查看 B").getAttribute("aria-pressed"), "true");
    assert.deepEqual(h.current().queue, initial.queue); assert.equal(h.current().media.currentTime, 18);
    assert.equal(h.current().media.status, "playing"); assert.equal(h.current().note, "Unstored inspection draft");
    await h.doubleClick("查看 B");
    assert.deepEqual(h.calls.uses, ["b"]); assert.equal(h.calls.loads, initialCalls.loads + 1);
    assert.equal(h.current().current?.title, "B");
    assert.equal(h.doc.querySelector(".mm-player-projection")?.hasAttribute("hidden"), false);
    assert.equal(h.doc.querySelector("video"), h.nodes.get(h.first));
    await h.click("资源目录"); await h.click("播放 C");
    assert.deepEqual(h.calls.uses, ["b", "c"]); assert.equal(h.current().current?.title, "C");
    assert.equal(h.doc.querySelector(".mm-player-projection")?.hasAttribute("hidden"), false);
    await act(async () => { h.module.setMode(h.first, "page"); });
    await h.openPlaylist();
    const beforePlaylist = h.current(), playlistLoads = h.calls.loads;
    await h.click("查看 A"); assert.deepEqual(h.current(), beforePlaylist); assert.equal(h.calls.loads, playlistLoads);
    await h.doubleClick("查看 A");
    assert.equal(h.calls.loads, playlistLoads + 1); assert.equal(h.current().currentEntryId, "a");
    assert.equal(h.current().context?.id, "library");
    assert.equal(h.doc.querySelector(".mm-player-projection")?.hasAttribute("hidden"), false);
    await h.openPlaylist(); await h.click("播放 B");
    assert.equal(h.current().currentEntryId, "b");
    assert.equal(h.doc.querySelector(".mm-player-projection")?.hasAttribute("hidden"), false);
    await h.openPlaylist(); await h.click("播放歌单");
    assert.equal(h.current().currentEntryId, "a");
    assert.equal(h.doc.querySelector(".mm-player-projection")?.hasAttribute("hidden"), false);
    await h.click("我的歌单"); await h.click("播放 Library");
    assert.equal(h.doc.querySelector(".mm-player-projection")?.hasAttribute("hidden"), false);
    await h.click("最近播放");
    const beforeRecent = h.current(), recentLoads = h.calls.loads;
    await h.click("查看 C"); assert.deepEqual(h.current(), beforeRecent); assert.equal(h.calls.loads, recentLoads);
    await h.doubleClick("查看 C");
    assert.equal(h.calls.loads, recentLoads + 1); assert.equal(h.current().currentEntryId, "c");
    assert.equal(h.doc.querySelector(".mm-player-projection")?.hasAttribute("hidden"), false);
    await h.click("最近播放"); await h.click("播放 A");
    assert.equal(h.current().currentEntryId, "a");
    assert.equal(h.doc.querySelector(".mm-player-projection")?.hasAttribute("hidden"), false);
    assert.deepEqual(h.calls.uses, ["b", "c", "c"], "recent C retains its recorded resource route; recent A retains its playlist route");
    assert.equal(h.calls.details.length, 0); assert.equal(h.calls.reveals, 0);
  } finally { await h.close(); }
});

test("mounted inspection refuses unacquired metadata, contains refused/mismatched reads and fences instance changes", async () => {
  let mode: "reject" | "mismatch" | "success" | "deferred" = "reject";
  let finish!: (value: MultimediaResourceDetail) => void;
  let pendingSignal: AbortSignal | null = null;
  const h = await inspectionHarness((resource, signal) => {
    if (mode === "reject") throw new Error("Fixture authorization denied");
    if (mode === "deferred") { pendingSignal = signal; return new Promise(resolve => { finish = resolve; }); }
    const value = detailFor(resource);
    return Promise.resolve(mode === "mismatch" ? { ...value, sourceRevision: "unrelated-source", fields: [] } : value);
  });
  try {
    const original = h.current(), originalLoads = h.calls.loads;
    await h.click("更多资源信息");
    assert.match(h.doc.querySelector(".mm-resource-details")!.textContent!, /资源资料未能读取，请刷新重试/u);
    assert.equal(h.doc.querySelector('[aria-label="正式资源资料"]'), null);
    assert.deepEqual(h.calls.details[0], original.current, "the details port only receives the actual accepted ResourceInfo");
    mode = "mismatch"; await h.click("刷新资源资料");
    assert.match(h.doc.querySelector(".mm-resource-details")!.textContent!, /资源资料与所选来源不一致/u);
    assert.doesNotMatch(h.doc.querySelector(".mm-resource-details")!.textContent!, /正在读取资源资料/u);
    mode = "success"; await h.click("刷新资源资料");
    assert.match(h.doc.querySelector('[aria-label="正式资源资料"]')!.textContent!, /approved metadata A/u);
    mode = "deferred"; await h.click("刷新资源资料");
    await h.click("资源目录"); await h.click("查看 B 信息");
    assert.equal((pendingSignal as AbortSignal | null)?.aborted, true);
    const readsBeforeUnknown = h.calls.details.length;
    await act(async () => { finish(detailFor(original.current!)); });
    assert.equal(h.calls.details.length, readsBeforeUnknown);
    assert.equal(h.doc.querySelector('[aria-label="正式资源资料"]'), null);
    assert.doesNotMatch(h.doc.querySelector(".mm-resource-details")!.textContent!, /approved metadata A|accepted-source-A|accepted-location-A/u);
    assert.match(h.doc.querySelector(".mm-resource-details")!.textContent!, /正式资料暂不可用/u);
    assert.deepEqual(h.current(), original); assert.equal(h.calls.loads, originalLoads); assert.equal(h.calls.reveals, 0);
    await h.click("返回资源目录");
    mode = "success"; await h.click("查看 A 信息");
    assert.match(h.doc.querySelector('[aria-label="正式资源资料"]')!.textContent!, /approved metadata A/u);
    assert.equal(h.calls.details.at(-1)?.revision, "accepted-source-A", "catalog row revisions never replace source identity");
    await h.click("返回资源目录"); await h.click("查看 B 信息");
    const readsBeforeSwitch = h.calls.details.length;
    await act(async () => { h.module.selectInstance(h.second); });
    assert.equal(h.doc.querySelector(".mm-resource-details"), null);
    assert.equal(h.doc.querySelector(".mm-inspector h2")?.textContent, "C");
    assert.equal(h.doc.querySelector(".mm-current-copy h2")?.textContent, "C");
    assert.equal(h.doc.querySelector(".mm-player-projection")?.hasAttribute("hidden"), false);
    assert.equal(h.calls.details.length, readsBeforeSwitch);
    await h.click("查看当前资源信息");
    assert.equal(h.calls.details.at(-1)?.revision, "accepted-source-C");
    assert.match(h.doc.querySelector('[aria-label="正式资源资料"]')!.textContent!, /approved metadata C/u);
    await act(async () => { h.module.selectInstance(h.first); });
    assert.equal(h.doc.querySelector(".mm-resource-details"), null);
    assert.equal(h.doc.querySelector(".mm-inspector h2")?.textContent, "A");
    assert.deepEqual(h.current(), original, "switching views/instances cannot rewrite accepted playback state");
  } finally { await h.close(); }
});
