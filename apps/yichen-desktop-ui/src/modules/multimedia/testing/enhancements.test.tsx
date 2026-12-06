import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { act } from "react";
import { createMultimediaModule } from "../module/multimedia-module.js";
import { App } from "../ui/app.js";
import { PlayerControls } from "../ui/panels.js";
import { RESERVED_MESSAGE, resourceKey, type MediaPort, type MediaSnapshot, type MediaSource, type Playlist,
  type PlaylistEntry, type ResourcePort, type ResourceRef, type ResolveResult } from "../contracts.js";
import { VIDEO_OVERLAY_DEFAULT_SETTINGS } from "../../../tools/video-tool/video-overlay.js";

const { JSDOM, VirtualConsole } = createRequire(import.meta.url)("jsdom");
const tick = () => new Promise<void>(resolve => setImmediate(resolve));
const ref = (id: string): ResourceRef => ({ kind: "local", resourceId: "package", itemId: id });
const entry = (id: string): PlaylistEntry => ({ id, ref: ref(id), title: id, availability: "unchecked" });
const list = (): Playlist => ({ id: "source", name: "Source", entries: [entry("a"), entry("b"), entry("c")] });
function available(reference: ResourceRef, release?: () => void): ResolveResult {
  return { status: "available", resource: { ref: reference, title: reference.kind === "local" ? reference.itemId : "Temporary", revision: "r1",
    mimeType: "audio/wav", location: "accepted source location" }, source: { kind: "bytes", bytes: new Uint8Array([1]), mimeType: "audio/wav" }, release };
}

class Media implements MediaPort {
  state: MediaSnapshot = { status: "idle", currentTime: 0, duration: 90, volume: 1, muted: false,
    rate: 1, picture: "absent", width: 0, height: 0, error: null };
  listeners = new Set<(snapshot: MediaSnapshot) => void>();
  loads = 0;
  disposals = 0;
  readonly element: HTMLVideoElement | null;
  constructor(document?: Document) { this.element = document?.createElement("video") ?? null; }
  update(patch: Partial<MediaSnapshot>) { this.state = { ...this.state, ...patch }; this.listeners.forEach(listener => listener(this.snapshot())); }
  async load(_source: MediaSource) { this.loads += 1; this.update({ status: "ready", currentTime: 0 }); }
  async play() { this.update({ status: "playing" }); }
  pause() { this.update({ status: "paused" }); }
  seek(currentTime: number) { this.update({ currentTime }); }
  setVolume(volume: number) { this.update({ volume }); }
  setMuted(muted: boolean) { this.update({ muted }); }
  setRate(rate: number) { this.update({ rate }); }
  snapshot() { return { ...this.state }; }
  subscribe(listener: (snapshot: MediaSnapshot) => void) { this.listeners.add(listener); return () => { this.listeners.delete(listener); }; }
  attach(target: HTMLElement | null, visible: boolean) { if (this.element) { if (target && visible) target.append(this.element); else this.element.remove(); } }
  dispose() { this.disposals += 1; this.element?.remove(); this.listeners.clear(); }
  end() { this.update({ status: "ended", currentTime: 90 }); }
}

function harness(options: { initial?: Playlist[]; resolve?: ResourcePort["resolve"]; random?: () => number; document?: Document; persist?: boolean } = {}) {
  const media = new Map<string, Media>();
  const resolved: string[] = [], saved: Playlist[][] = [];
  const module = createMultimediaModule({ initialPlaylists: options.initial ?? [list()], random: options.random ?? (() => 0),
    createMedia(id) { const core = new Media(options.document); media.set(id, core); return core; },
    text: { create() { let text = ""; return { getText: () => text, replaceText(value) { text = value; return text; } }; } },
    resources: { resolve(reference, signal, id) { resolved.push(resourceKey(reference));
      return options.resolve ? options.resolve(reference, signal, id) : Promise.resolve(available(reference)); } },
    persistence: options.persist ? { load: async () => options.initial ?? [list()], save: async playlists => { saved.push(structuredClone(playlists)); } } : undefined,
  });
  const id = module.snapshot().activeInstanceId;
  return { module, id, media, resolved, saved, core: media.get(id)!, current: () => module.snapshot().instances.find(instance => instance.id === id)! };
}

test("shuffle is a finite round with accepted history and explicit selection starts another round", async () => {
  const h = harness();
  try {
    h.module.repeat(h.id, "shuffle");
    await h.module.playPlaylist(h.id, "source", "a");
    await h.module.next(h.id); assert.equal(h.current().currentEntryId, "b");
    await h.module.previous(h.id); assert.equal(h.current().currentEntryId, "a");
    await h.module.next(h.id); assert.equal(h.current().currentEntryId, "b");
    await h.module.next(h.id); assert.equal(h.current().currentEntryId, "c");
    const loads = h.core.loads;
    await h.module.next(h.id);
    assert.equal(h.core.loads, loads);
    assert.match(h.module.snapshot().notice!, /本轮随机播放已结束/u);
    h.core.end(); await tick();
    assert.equal(h.core.loads, loads, "automatic next must not start another random round");
    await h.module.playQueueEntry(h.id, "a");
    h.module.moveQueueEntry(h.id, "c", -1);
    h.module.removeQueueEntry(h.id, "b");
    await h.module.next(h.id);
    assert.equal(h.current().currentEntryId, "c");
    assert.deepEqual(h.current().queue.map(item => item.id), ["a", "c"], "shuffle never rewrites the accepted queue order");
    await h.module.previous(h.id); assert.equal(h.current().currentEntryId, "a");
    h.module.repeat(h.id, "all"); h.module.repeat(h.id, "shuffle");
    await h.module.next(h.id); assert.equal(h.current().currentEntryId, "c");
  } finally { h.module.dispose(); await h.module.flush(); }
});

test("shuffle skips rejected sources once and cannot put failed candidates into playback history", async () => {
  const h = harness({ resolve: async reference => reference.kind === "local" && reference.itemId === "b"
    ? { status: "invalid", message: "Missing" } : available(reference) });
  try {
    h.module.repeat(h.id, "shuffle");
    await h.module.playPlaylist(h.id, "source"); await h.module.next(h.id);
    assert.equal(h.current().currentEntryId, "c");
    assert.equal(h.resolved.filter(key => key === resourceKey(ref("b"))).length, 1);
    await h.module.previous(h.id); assert.equal(h.current().currentEntryId, "a");
    await h.module.next(h.id); assert.equal(h.current().currentEntryId, "c");
    await h.module.next(h.id);
    assert.equal(h.resolved.filter(key => key === resourceKey(ref("b"))).length, 1);
    assert.equal(h.current().queue.find(item => item.id === "b")!.availability, "invalid");
  } finally { h.module.dispose(); await h.module.flush(); }
});

test("invalid random providers fail before interrupting an accepted decoder", async () => {
  const h = harness({ random: () => Number.NaN });
  try {
    await h.module.playPlaylist(h.id, "source");
    h.module.repeat(h.id, "shuffle");
    await h.module.next(h.id);
    assert.equal(h.current().media.status, "playing");
    assert.equal(h.current().currentEntryId, "a");
    assert.equal(h.current().loading, false);
    assert.equal(h.core.loads, 1);
    assert.match(h.module.snapshot().notice!, /随机播放/u);
  } finally { h.module.dispose(); await h.module.flush(); }
});

test("clearing stops only its temporary queue, rejects late sources and preserves playlists, drafts and another session", async () => {
  let finish!: (result: ResolveResult) => void;
  let releases = 0;
  const h = harness({ resolve: reference => reference.kind === "local" && reference.itemId === "late"
    ? new Promise(resolve => { finish = resolve; }) : Promise.resolve(available(reference, () => { releases += 1; })) });
  try {
    await h.module.playPlaylist(h.id, "source");
    const second = h.module.createInstance()!;
    await h.module.playPlaylist(second, "source");
    h.module.setNote(h.id, "Keep my draft");
    const pending = h.module.playEntries(h.id, [entry("late")]);
    await tick();
    h.module.clearQueue(h.id);
    finish(available(ref("late"), () => { releases += 1; })); await pending; await h.module.flush();
    assert.equal(h.current().current, null); assert.equal(h.current().context, null);
    assert.deepEqual(h.current().queue, []); assert.equal(h.current().loading, false);
    assert.equal(h.current().note, "Keep my draft"); assert.equal(h.current().media.status, "paused");
    assert.equal(h.core.loads, 1); assert.equal(h.core.disposals, 0);
    assert.equal(h.module.snapshot().playlists[0]!.entries.length, 3);
    assert.equal(h.module.snapshot().instances.find(instance => instance.id === second)!.media.status, "playing");
    assert.equal(releases, 2, "the old accepted source and late rejected source each release once");
  } finally { h.module.dispose(); await h.module.flush(); }
});

test("queue save uses one original persistence operation and rejects temporary references or budget overflow atomically", async () => {
  const h = harness({ persist: true });
  try {
    await h.module.ready; await h.module.playPlaylist(h.id, "source");
    h.module.moveQueueEntry(h.id, "c", -1); h.module.setNote(h.id, "Not persisted");
    await h.module.flush(); const before = h.saved.length;
    const id = h.module.saveQueueAsPlaylist(h.id, "Saved queue")!;
    await h.module.flush();
    assert.equal(h.saved.length, before + 1);
    const saved = h.module.snapshot().playlists.find(playlist => playlist.id === id)!;
    assert.deepEqual(saved.entries.map(item => resourceKey(item.ref)), ["a", "c", "b"].map(id => resourceKey(ref(id))));
    assert.equal(h.current().context?.id, "source");
    assert.equal(JSON.stringify(h.saved.at(-1)).includes("Not persisted"), false);
    assert.equal(JSON.stringify(h.saved.at(-1)).includes("bytes"), false);
    h.module.clearQueue(h.id);
    assert.equal(h.module.snapshot().playlists.find(playlist => playlist.id === id)!.entries.length, 3);
    const count = h.module.snapshot().playlists.length;
    assert.equal(h.module.saveQueueAsPlaylist(h.id, "Empty"), null);
    await h.module.playEntries(h.id, [{ ...entry("temporary"), ref: { kind: "preview", id: "temporary" } }]);
    assert.equal(h.module.saveQueueAsPlaylist(h.id, "Temporary"), null);
    assert.equal(h.module.snapshot().playlists.length, count);
    assert.match(h.module.snapshot().notice!, /临时文件/u);
    const hold = await h.module.holdForExit();
    h.module.clearQueue(h.id); assert.equal(h.current().queue.length, 1);
    assert.equal(h.module.saveQueueAsPlaylist(h.id, "Held"), null);
    hold.release();
  } finally { h.module.dispose(); await h.module.flush(); }
  const capped = harness({ initial: Array.from({ length: 100 }, (_, index) => ({ id: `list-${index}`, name: "Existing", entries: [] })) });
  try {
    await capped.module.playEntries(capped.id, [entry("a")]);
    const before = capped.module.snapshot().playlists;
    assert.equal(capped.module.saveQueueAsPlaylist(capped.id, "No room"), null);
    assert.deepEqual(capped.module.snapshot().playlists, before);
  } finally { capped.module.dispose(); await capped.module.flush(); }
});

test("mounted queue commands require clear confirmation and resource details return to the same decoder", async () => {
  const errors: unknown[] = [];
  const console = new VirtualConsole();
  console.on("jsdomError", (error: unknown) => errors.push(error));
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://preview.invalid/", virtualConsole: console });
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({ window: dom.window, document: dom.window.document,
    HTMLElement: dom.window.HTMLElement, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  }
  // React DOM must detect browser input capabilities after the test DOM exists.
  const { createRoot } = await import("react-dom/client");
  const doc = dom.window.document as Document, h = harness({ document: doc });
  const root = createRoot(doc.getElementById("root")!);
  const click = async (label: string) => {
    const button = doc.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`);
    assert.ok(button, `missing ${label}`); await act(async () => { button.click(); });
  };
  try {
    await h.module.playPlaylist(h.id, "source"); h.module.seek(h.id, 23);
    await act(async () => { root.render(<App module={h.module} />); });
    await click("将队列另存为歌单");
    await act(async () => { doc.querySelector<HTMLFormElement>(".mm-name-form")!.dispatchEvent(new dom.window.Event("submit", { bubbles: true, cancelable: true })); });
    assert.equal(h.module.snapshot().playlists.length, 2);
    await click("清空播放队列"); await click("取消清空播放队列");
    assert.equal(h.current().media.status, "playing"); assert.equal(h.current().queue.length, 3);
    await click("更多资源信息");
    assert.ok(doc.querySelector('[aria-label="当前资源信息"]')?.textContent?.includes("accepted source location"));
    assert.equal(doc.querySelectorAll('[aria-label="当前资源信息"] a').length, 0, "displayed location is not a new file access action");
    await click("返回播放器"); assert.equal(h.current().media.currentTime, 23); assert.equal(h.core.loads, 1);
    await act(async () => { h.module.setMode(h.id, "audio"); });
    await click("更多资源信息"); assert.ok(doc.querySelector('[aria-label="当前资源信息"]'));
    await click("返回播放器");
    await act(async () => { h.module.setMode(h.id, "page"); });
    let finishReveal!: () => void;
    const revealGate = new Promise<void>(done => { finishReveal = done; });
    let revealSignal: AbortSignal | null = null, nativeReveals = 0;
    await act(async () => { root.render(<App module={h.module} resourceDetails={{
      load: async (resource, signal) => {
        signal.throwIfAborted();
        return { ref: resource.ref, sourceRevision: resource.revision, metadataRevision: "credential-1", source: "资源凭证",
          updatedAt: 1, fields: [], comments: [], commentsError: null, canReveal: true };
      },
      async reveal(resource, mode, signal) {
        assert.equal(resource.ref.kind, "local"); assert.equal(mode, "select_target"); revealSignal = signal;
        await revealGate; if (!signal.aborted) nativeReveals++;
      },
    }} />); });
    await click("资源凭证"); assert.ok(doc.querySelector('[aria-label="正式资源资料"]'));
    await click("返回播放器");
    await click("打开所在位置");
    await act(async () => { await h.module.playQueueEntry(h.id, "b"); });
    assert.equal((revealSignal as AbortSignal | null)?.aborted, true, "source intent/generation changes fence late native location work");
    await act(async () => { finishReveal(); await tick(); }); assert.equal(nativeReveals, 0);
    await click("清空播放队列"); await click("确认清空播放队列");
    assert.equal(h.current().queue.length, 0); assert.equal(h.core.disposals, 0);
    assert.equal(doc.querySelector<HTMLInputElement>('[aria-label="播放进度"]')!.disabled, true);
    const instance = h.current(), snapshot = h.module.snapshot();
    await act(async () => { root.render(<PlayerControls instance={instance} snapshot={snapshot} module={h.module}
      perform={action => { void action(); }} tab="preview" onTab={() => {}} onAddCurrent={() => {}} />); });
    const browse = [...doc.querySelectorAll<HTMLButtonElement>("button")].find(button => button.textContent === "资源目录")!;
    await act(async () => { browse.click(); });
    assert.equal(h.module.snapshot().notice, RESERVED_MESSAGE);
    await act(async () => { h.module.dismissNotice(); root.render(<PlayerControls instance={instance} snapshot={snapshot} module={h.module}
      perform={action => { void action(); }} tab="settings" onTab={() => {}} onAddCurrent={() => {}} overlaySettings={VIDEO_OVERLAY_DEFAULT_SETTINGS} />); });
    const direction = doc.querySelector<HTMLSelectElement>('[aria-label="弹幕方向"]')!;
    await act(async () => { direction.value = "left_to_right"; direction.dispatchEvent(new dom.window.Event("change", { bubbles: true })); });
    assert.equal(h.module.snapshot().notice, RESERVED_MESSAGE);
    assert.deepEqual(errors, [], "jsdom runtime errors must fail this mounted fixture");
  } finally {
    await act(async () => { root.unmount(); }); h.module.dispose(); await h.module.flush(); dom.window.close();
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor); else Reflect.deleteProperty(globalThis, name);
    }
  }
});
