import assert from "node:assert/strict";
import test from "node:test";
import {
  RESERVED_MESSAGE,
  resourceKey,
  type MediaPort,
  type MediaSnapshot,
  type MediaSource,
  type Playlist,
  type PlaylistEntry,
  type PlaylistPersistence,
  type ResourcePort,
  type ResourceRef,
  type ResolveResult,
  type TextPort,
} from "../src/modules/multimedia/contracts.js";
import { createMultimediaModule, type MultimediaModule } from "../src/modules/multimedia/module/index.js";
import { recentPlaylistEntry } from "../src/modules/multimedia/adapters/recent-playback.js";

function deferred<T>() {
  let resolve!: (value: T | PromiseLike<T>) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

const flush = () => new Promise<void>((resolve) => setImmediate(resolve));
const ref = (id: string): ResourceRef => ({ kind: "preview", id });
const entry = (id: string, resourceId = id): PlaylistEntry => ({ id, ref: ref(resourceId), title: `old ${resourceId}`, availability: "unchecked" });
const playlist = (id = "list", entries = [entry("a"), entry("b"), entry("c")]): Playlist => ({ id, name: `playlist ${id}`, entries });

function available(reference: ResourceRef, title = "current title", revision = "r2", release?: () => void): ResolveResult {
  return {
    status: "available",
    resource: { ref: reference, title, revision, subtitle: "current subtitle" },
    source: { kind: "reference", sourceId: resourceKey(reference), url: "https://preview.invalid/source", displayName: title, mimeType: "audio/wav", sizeBytes: 10 },
    release,
  };
}

class FakeMedia implements MediaPort {
  state: MediaSnapshot = {
    status: "idle", currentTime: 0, duration: 120, volume: 1, muted: false,
    rate: 1, picture: "unknown", width: 0, height: 0, error: null,
  };
  listeners = new Set<(state: MediaSnapshot) => void>();
  loads: MediaSource[] = [];
  playCalls = 0;
  pauseCalls = 0;
  disposeCalls = 0;
  attachments: Array<{ target: HTMLElement | null; visible: boolean }> = [];
  nextLoadGate: ReturnType<typeof deferred<void>> | null = null;
  nextPlayGate: ReturnType<typeof deferred<void>> | null = null;
  failLoad = new Set<string>();
  playError: Error | null = null;
  controlError: Error | null = null;
  sourceGeneration = 0;
  playGeneration = 0;

  emit(patch: Partial<MediaSnapshot>) {
    this.state = { ...this.state, ...patch };
    for (const listener of this.listeners) listener(this.snapshot());
  }

  async load(source: MediaSource) {
    const generation = ++this.sourceGeneration;
    this.playGeneration += 1;
    this.loads.push(source);
    this.emit({ status: "loading", currentTime: 0 });
    const gate = this.nextLoadGate;
    this.nextLoadGate = null;
    if (gate) await gate.promise;
    if (this.disposeCalls) throw new Error("disposed");
    if (generation !== this.sourceGeneration) return;
    if (source.kind === "reference" && this.failLoad.has(source.sourceId)) {
      this.emit({ status: "error", error: "unsupported codec" });
      throw new Error("unsupported codec");
    }
    this.emit({ status: "ready", error: null });
  }

  async play() {
    const sourceGeneration = this.sourceGeneration;
    const playGeneration = ++this.playGeneration;
    this.playCalls += 1;
    const gate = this.nextPlayGate;
    this.nextPlayGate = null;
    if (gate) await gate.promise;
    if (sourceGeneration !== this.sourceGeneration || playGeneration !== this.playGeneration) return;
    if (this.playError) throw this.playError;
    if (this.disposeCalls) throw new Error("disposed");
    this.emit({ status: "playing" });
  }

  pause() {
    this.playGeneration += 1;
    this.pauseCalls += 1;
    if (this.controlError) throw this.controlError;
    if (this.state.status === "playing" || this.state.status === "ready") this.emit({ status: "paused" });
  }

  seek(currentTime: number) { if (this.controlError) throw this.controlError; this.emit({ currentTime }); }
  setVolume(volume: number) { if (this.controlError) throw this.controlError; this.emit({ volume }); }
  setMuted(muted: boolean) { if (this.controlError) throw this.controlError; this.emit({ muted }); }
  setRate(rate: number) { if (this.controlError) throw this.controlError; this.emit({ rate }); }
  snapshot() { return { ...this.state }; }
  subscribe(listener: (state: MediaSnapshot) => void) { this.listeners.add(listener); return () => { this.listeners.delete(listener); }; }
  attach(target: HTMLElement | null, visible: boolean) { if (this.controlError) throw this.controlError; this.attachments.push({ target, visible }); }
  dispose() { this.disposeCalls += 1; this.emit({ status: "disposed" }); }
  end() { this.emit({ status: "ended", currentTime: 120 }); }
}

function harness(options: {
  initial?: Playlist[];
  resolve?: ResourcePort["resolve"];
  persistence?: PlaylistPersistence;
  normalizeText?: (value: string) => string;
} = {}) {
  const media = new Map<string, FakeMedia>();
  const calls: Array<{ ref: ResourceRef; signal: AbortSignal }> = [];
  const drafts = new Map<string, { text: string; writes: number }>();
  const textPort: TextPort = {
    create(id) {
      const state = { text: "", writes: 0 };
      drafts.set(id, state);
      return {
        getText: () => state.text,
        replaceText(value) {
          state.writes += 1;
          state.text = options.normalizeText ? options.normalizeText(value) : value;
          return state.text;
        },
      };
    },
  };
  const module = createMultimediaModule({
    createMedia(id) { const core = new FakeMedia(); media.set(id, core); return core; },
    resources: {
      resolve(reference, signal, instanceId) {
        calls.push({ ref: reference, signal });
        return options.resolve ? options.resolve(reference, signal, instanceId) : Promise.resolve(available(reference));
      },
    },
    text: textPort,
    initialPlaylists: options.initial,
    persistence: options.persistence,
  });
  const id = module.snapshot().activeInstanceId;
  return { module, id, media, calls, drafts, core: media.get(id)! };
}

function current(module: MultimediaModule, id = module.snapshot().activeInstanceId) {
  return module.snapshot().instances.find((instance) => instance.id === id)!;
}

test("recent playback remembers its accepted source but re-resolves the live playlist and resource reference", async () => {
  const h = harness({ initial: [playlist()] });
  try {
    await h.module.playPlaylist(h.id, "list", "b");
    const recent = h.module.snapshot().recent[0]!;
    assert.deepEqual(recent.context, { kind: "playlist", id: "list", name: "playlist list" });
    assert.ok(Object.isFrozen(recent.context));
    h.module.movePlaylistEntry("list", "b", -1);
    h.module.renamePlaylist("list", "Renamed source");
    assert.deepEqual(recentPlaylistEntry(h.module.snapshot().playlists, recent), { playlistId: "list", entryId: "b" });
    await h.module.playPlaylist(h.id, "list", "b");
    assert.deepEqual(current(h.module).queue.map(item => item.id), ["b", "a", "c"]);
    assert.equal(h.calls.length, 2, "recent replay must still resolve the current source through the injected port");
    assert.equal(h.module.snapshot().recent[0]!.context?.name, "Renamed source");
    h.module.removeFromPlaylist("list", "b");
    assert.equal(recentPlaylistEntry(h.module.snapshot().playlists, recent), null);
    h.module.deletePlaylist("list");
    assert.equal(recentPlaylistEntry(h.module.snapshot().playlists, recent), null);
    const { context: _context, ...legacy } = recent;
    assert.equal(recentPlaylistEntry([playlist()], legacy), null, "old records without context have unknown origin");
    assert.equal(recentPlaylistEntry([playlist()], { ...recent, context: null }), null);
    const external = { kind: "external" as const, providerId: "provider-a", resourceId: "same-id" };
    const source = { ...playlist(), entries: [{ ...entry("b"), ref: external }] };
    assert.equal(recentPlaylistEntry([source], { ...recent, ref: { ...external, providerId: "provider-b" } }), null);
    assert.equal(recentPlaylistEntry([source], { ...recent, ref: { kind: "local", resourceId: "provider-a", itemId: "same-id" } }), null);
    assert.deepEqual(recent.context, { kind: "playlist", id: "list", name: "playlist list" }, "published recent source cannot mutate with later edits");
  } finally { h.module.dispose(); }
});

test("initial snapshot is cached, deeply immutable and all four presentations retain one core/buffer", () => {
  const h = harness();
  const initial = h.module.snapshot();
  assert.equal(initial.instances.length, 1);
  assert.equal(initial, h.module.snapshot());
  assert.ok(Object.isFrozen(initial.instances[0]!.media));
  h.module.setNote(h.id, "shared draft");
  for (const mode of ["compact", "audio", "study", "page"] as const) {
    h.module.setMode(h.id, mode);
    h.module.attach(h.id, null, mode !== "audio");
    assert.equal(current(h.module).mode, mode);
    assert.equal(current(h.module).note, "shared draft");
  }
  assert.equal(h.media.size, 1);
  assert.equal(h.drafts.size, 1);
  assert.equal(h.core.loads.length, 0);
  assert.notEqual(initial, h.module.snapshot());
  assert.equal(h.module.snapshot(), h.module.snapshot());
  h.module.dispose();
});

test("five independent instances retain separate queues, contexts, drafts and simultaneous audio", async () => {
  const h = harness({ initial: [playlist()] });
  const ids = [h.id, ...Array.from({ length: 4 }, () => h.module.createInstance()!)];
  assert.equal(h.module.createInstance(), null);
  assert.match(h.module.snapshot().notice!, /5/);
  for (const [index, id] of ids.entries()) {
    await h.module.playEntries(id, [entry(`track-${index}`)]);
    h.module.setNote(id, `draft ${index}`);
    h.module.seek(id, index + 1);
    h.module.volume(id, index / 5);
    h.module.repeat(id, index % 2 ? "all" : "one");
  }
  h.module.selectInstance(ids[0]!);
  assert.equal(h.module.snapshot().activeInstanceId, ids[0]!);
  ids.forEach((id, index) => {
    const state = current(h.module, id);
    assert.equal(state.note, `draft ${index}`);
    assert.equal(state.queue[0]!.id, `track-${index}`);
    assert.equal(state.media.currentTime, index + 1);
    assert.equal(state.media.volume, index / 5);
    assert.equal(state.media.status, "playing");
    assert.equal(state.context?.kind, "preview");
    assert.equal(h.media.get(id)!.disposeCalls, 0);
  });
  h.module.dispose();
});

test("explicit destroy releases only the requested instance, including the last instance", async () => {
  let releases = 0;
  const h = harness({ resolve: async (reference) => available(reference, "track", "r1", () => { releases += 1; }) });
  const second = h.module.createInstance()!;
  await h.module.playEntries(h.id, [entry("a")]);
  await h.module.playEntries(second, [entry("b")]);
  h.module.destroyInstance(second);
  await flush();
  assert.equal(h.media.get(second)!.disposeCalls, 1);
  assert.equal(h.media.get(second)!.listeners.size, 0);
  assert.equal(h.core.disposeCalls, 0);
  assert.equal(current(h.module, h.id).media.status, "playing");
  assert.equal(releases, 1);
  h.module.destroyInstance(h.id);
  assert.equal(h.module.snapshot().instances.length, 0);
  assert.equal(h.module.snapshot().activeInstanceId, "");
  assert.equal(h.core.disposeCalls, 1);
  const replacement = h.module.createInstance();
  assert.ok(replacement);
  assert.notEqual(replacement, h.id);
  h.module.dispose();
  await flush();
  assert.equal(releases, 2);
});

test("text edits use the injected standard buffer and never enter playlist persistence", async () => {
  const saved: Playlist[][] = [];
  const h = harness({ normalizeText: (value) => value.replace(/\r\n/g, "\n"), persistence: {
    load: async () => [], save: async (value) => { saved.push(value); },
  } });
  await h.module.ready;
  h.module.setNote(h.id, "private\r\ndraft");
  assert.equal(current(h.module).note, "private\ndraft");
  assert.equal(h.drafts.get(h.id)!.writes, 1);
  await h.module.playEntries(h.id, [entry("a")]);
  assert.equal(h.module.snapshot().recent.length, 1);
  h.module.createPlaylist("only playlists");
  await flush();
  assert.equal(saved.length, 1);
  assert.equal(JSON.stringify(saved).includes("private"), false);
  assert.equal(JSON.stringify(saved).includes("playedAt"), false);
  h.module.dispose();
});

test("playlist names are bounded and additions are cloned, rekeyed and deduplicated by resource identity", () => {
  const h = harness();
  assert.equal(h.module.createPlaylist("   "), null);
  const id = h.module.createPlaylist(` ${"x".repeat(100)} `)!;
  assert.equal(h.module.snapshot().playlists[0]!.name.length, 80);
  const incoming = entry("source-entry", "same-resource");
  h.module.addToPlaylist(id, [incoming, incoming, entry("source-entry", "different-resource")]);
  const saved = h.module.snapshot().playlists[0]!;
  assert.equal(saved.entries.length, 2);
  assert.equal(new Set(saved.entries.map((item) => item.id)).size, 2);
  assert.notEqual(saved.entries[0]!.id, incoming.id);
  incoming.title = "mutated outside";
  assert.notEqual(h.module.snapshot().playlists[0]!.entries[0]!.title, incoming.title);
  h.module.renamePlaylist(id, " renamed ");
  assert.equal(h.module.snapshot().playlists[0]!.name, "renamed");
  h.module.movePlaylistEntry(id, saved.entries[0]!.id, 1);
  h.module.removeFromPlaylist(id, saved.entries[0]!.id);
  assert.equal(h.module.snapshot().playlists[0]!.entries.length, 1);
  h.module.deletePlaylist(id);
  assert.equal(h.module.snapshot().playlists.length, 0);
  h.module.dispose();
});

test("queue editing is isolated from playlists and playlist edits do not replace an accepted playback context", async () => {
  const h = harness({ initial: [playlist()] });
  await h.module.playPlaylist(h.id, "list");
  h.module.moveQueueEntry(h.id, "b", -1);
  h.module.removeQueueEntry(h.id, "c");
  assert.deepEqual(current(h.module).queue.map((item) => item.id), ["b", "a"]);
  assert.deepEqual(h.module.snapshot().playlists[0]!.entries.map((item) => item.id), ["a", "b", "c"]);
  h.module.removeFromPlaylist("list", "a");
  h.module.renamePlaylist("list", "new name");
  h.module.deletePlaylist("list");
  assert.equal(current(h.module).context?.name, "playlist list");
  assert.deepEqual(current(h.module).queue.map((item) => item.id), ["b", "a"]);
  assert.equal(current(h.module).media.status, "playing");
  h.module.dispose();
});

test("selecting an accepted queue entry preserves queue-only removals, reordering and context", async () => {
  const h = harness({ initial: [playlist()] });
  await h.module.playPlaylist(h.id, "list");
  const context = current(h.module).context;
  h.module.moveQueueEntry(h.id, "c", -1);
  h.module.moveQueueEntry(h.id, "c", -1);
  h.module.removeQueueEntry(h.id, "b");
  await h.module.playQueueEntry(h.id, "c");
  assert.deepEqual(current(h.module).queue.map((item) => item.id), ["c", "a"]);
  assert.deepEqual(current(h.module).context, context);
  assert.equal(current(h.module).currentEntryId, "c");
  assert.equal(current(h.module).media.status, "playing");
  assert.deepEqual(h.module.snapshot().playlists[0]!.entries.map((item) => item.id), ["a", "b", "c"]);
  assert.deepEqual(h.calls.map((call) => resourceKey(call.ref)), [resourceKey(ref("a")), resourceKey(ref("c"))]);
  h.module.dispose();
});

test("accepted queue selection remains playable after its source playlist is deleted", async () => {
  const h = harness({ initial: [playlist()] });
  await h.module.playPlaylist(h.id, "list");
  const context = current(h.module).context;
  h.module.deletePlaylist("list");
  await h.module.playQueueEntry(h.id, "b");
  assert.equal(h.module.snapshot().playlists.length, 0);
  assert.equal(current(h.module).currentEntryId, "b");
  assert.equal(current(h.module).media.status, "playing");
  assert.deepEqual(current(h.module).queue.map((item) => item.id), ["a", "b", "c"]);
  assert.deepEqual(current(h.module).context, context);
  assert.equal(h.calls.length, 2);
  h.module.dispose();
});

test("accepted queue selection uses finite skip without restoring removed source-playlist entries", async () => {
  let missing = false;
  const h = harness({ initial: [playlist()], resolve: async (reference) =>
    missing ? { status: "invalid", message: "resource removed" } : available(reference) });
  await h.module.playPlaylist(h.id, "list");
  h.module.moveQueueEntry(h.id, "c", -1);
  h.module.moveQueueEntry(h.id, "c", -1);
  h.module.removeQueueEntry(h.id, "b");
  h.module.repeat(h.id, "all");
  missing = true;
  const resolvedBefore = h.calls.length;
  await h.module.playQueueEntry(h.id, "c");
  assert.equal(h.calls.length - resolvedBefore, 2);
  assert.deepEqual(current(h.module).queue.map((item) => item.id), ["c", "a"]);
  assert.ok(current(h.module).queue.every((item) => item.availability === "invalid"));
  assert.equal(current(h.module).currentEntryId, "a", "a new prepare failure preserves the prior accepted source");
  assert.equal(current(h.module).media.status, "playing");
  assert.equal(current(h.module).loading, false);
  assert.equal(current(h.module).context?.id, "list");
  h.module.dispose();
});

test("a missing accepted-queue entry reports an error without replacing or interrupting playback", async () => {
  const h = harness({ initial: [playlist()] });
  await h.module.playPlaylist(h.id, "list");
  await h.module.playQueueEntry(h.id, "not-in-queue");
  assert.equal(h.calls.length, 1);
  assert.equal(h.core.loads.length, 1);
  assert.equal(current(h.module).currentEntryId, "a");
  assert.equal(current(h.module).media.status, "playing");
  assert.deepEqual(current(h.module).queue.map((item) => item.id), ["a", "b", "c"]);
  assert.match(h.module.snapshot().notice!, /队列条目不存在/);
  h.module.dispose();
});

test("resource resolution happens only on playback and refreshes metadata in every matching playlist and queue", async () => {
  let revision = "r1";
  const h = harness({ initial: [playlist("one", [entry("a")]), playlist("two", [entry("a2", "a")])],
    resolve: async (reference) => available(reference, `title ${revision}`, revision) });
  assert.equal(h.calls.length, 0);
  const second = h.module.createInstance()!;
  await h.module.playPlaylist(h.id, "one");
  revision = "r2";
  await h.module.playPlaylist(second, "two");
  for (const list of h.module.snapshot().playlists) {
    assert.equal(list.entries[0]!.title, "title r2");
    assert.equal(list.entries[0]!.resourceRevision, "r2");
  }
  for (const instance of h.module.snapshot().instances) {
    assert.equal(instance.queue[0]!.resourceRevision, "r2");
    assert.equal(instance.current?.title, "title r2");
  }
  h.module.dispose();
});

for (const repeat of ["sequence", "all", "one"] as const) {
  test(`${repeat}: missing resource remains red and is skipped without changing the playlist order`, async () => {
    const h = harness({ initial: [playlist()], resolve: async (reference) =>
      resourceKey(reference) === resourceKey(ref("a")) ? { status: "invalid", message: "missing id" } : available(reference) });
    h.module.repeat(h.id, repeat);
    await h.module.playPlaylist(h.id, "list");
    assert.equal(current(h.module).currentEntryId, "b");
    assert.equal(h.module.snapshot().playlists[0]!.entries[0]!.availability, "invalid");
    assert.deepEqual(h.module.snapshot().playlists[0]!.entries.map((item) => item.id), ["a", "b", "c"]);
    assert.equal(h.calls.length, 2);
    assert.equal(h.module.snapshot().recent.length, 1);
    h.module.dispose();
  });

  test(`${repeat}: an entirely missing queue makes exactly one finite pass and stops`, async () => {
    const h = harness({ initial: [playlist()], resolve: async () => ({ status: "invalid", message: "missing" }) });
    h.module.repeat(h.id, repeat);
    await h.module.playPlaylist(h.id, "list");
    assert.equal(h.calls.length, 3);
    assert.equal(current(h.module).loading, false);
    assert.equal(current(h.module).current, null);
    assert.equal(current(h.module).currentEntryId, null);
    assert.ok(current(h.module).queue.every((item) => item.availability === "invalid"));
    assert.equal(h.core.playCalls, 0);
    assert.equal(h.module.snapshot().recent.length, 0);
    assert.match(current(h.module).message!, /没有可播放/);
    h.module.dispose();
  });
}

test("provider outages and thrown network errors are unavailable, never red invalid", async () => {
  let index = 0;
  const h = harness({ initial: [playlist()], resolve: async () => {
    index += 1;
    if (index === 1) return { status: "unavailable", message: "provider offline" };
    throw new Error("network timeout");
  } });
  await h.module.playPlaylist(h.id, "list");
  assert.equal(h.calls.length, 3);
  assert.ok(h.module.snapshot().playlists[0]!.entries.every((item) => item.availability === "unavailable"));
  h.module.dispose();
});

test("unconnected integrations preserve the exact reserved message", async () => {
  const h = harness({ resolve: async () => ({ status: "reserved", message: "provider's other text" }) });
  await h.module.playEntries(h.id, [entry("a")]);
  assert.equal(h.module.snapshot().notice, RESERVED_MESSAGE);
  assert.equal(current(h.module).message, RESERVED_MESSAGE);
  h.module.dismissNotice();
  h.module.reserve();
  assert.equal(h.module.snapshot().notice, RESERVED_MESSAGE);
  h.module.dispose();
});

test("unsupported source decoding releases the failed lease and skips without marking the ID missing", async () => {
  let releases = 0;
  const h = harness({ initial: [playlist()], resolve: async (reference) => available(reference, "title", "r1", () => { releases += 1; }) });
  h.core.failLoad.add(resourceKey(ref("a")));
  await h.module.playPlaylist(h.id, "list");
  await flush();
  assert.equal(current(h.module).currentEntryId, "b");
  assert.equal(h.module.snapshot().playlists[0]!.entries[0]!.availability, "unavailable");
  assert.equal(releases, 1);
  h.module.dispose();
});

test("source handoff accepts only a live successfully decoded source before playback", async () => {
  const accepted: string[] = [], released: string[] = [];
  const gate = deferred<void>();
  const h = harness({ initial: [playlist()], resolve: async reference => ({
    ...available(reference, "title", "r1", () => { released.push(resourceKey(reference)); }),
    async accept() {
      accepted.push(resourceKey(reference));
      assert.equal(h.core.snapshot().status, "ready");
      assert.equal(current(h.module).current, null);
      await gate.promise;
    },
  }) });
  h.core.failLoad.add(resourceKey(ref("a")));
  const pending = h.module.playPlaylist(h.id, "list");
  await flush();
  assert.deepEqual(accepted, [resourceKey(ref("b"))]);
  assert.equal(h.core.playCalls, 0);
  gate.resolve();
  await pending;
  assert.equal(current(h.module).currentEntryId, "b");
  assert.equal(h.core.playCalls, 1);
  assert.deepEqual(released, [resourceKey(ref("a"))]);
  h.module.dispose();
});

test("failed source handoff releases that lease and skips without reporting it as current", async () => {
  const accepted: string[] = [], released: string[] = [];
  const h = harness({ initial: [playlist()], resolve: async reference => ({
    ...available(reference, "title", "r1", () => { released.push(resourceKey(reference)); }),
    accept() {
      accepted.push(resourceKey(reference));
      if (resourceKey(reference) === resourceKey(ref("a"))) throw new Error("resource use no longer owned");
    },
  }) });
  await h.module.playPlaylist(h.id, "list");
  await flush();
  assert.deepEqual(accepted, [resourceKey(ref("a")), resourceKey(ref("b"))]);
  assert.deepEqual(released, [resourceKey(ref("a"))]);
  assert.equal(current(h.module).currentEntryId, "b");
  assert.equal(h.core.playCalls, 1);
  assert.ok(h.module.snapshot().recent.every(item => resourceKey(item.ref) !== resourceKey(ref("a"))));
  h.module.dispose();
});

test("a late accepted source cannot replace a newer generation or retain its lease", async () => {
  const gate = deferred<void>();
  const released: string[] = [];
  const h = harness({ resolve: async reference => ({
    ...available(reference, "title", "r1", () => { released.push(resourceKey(reference)); }),
    accept: () => resourceKey(reference) === resourceKey(ref("a")) ? gate.promise : undefined,
  }) });
  const old = h.module.playEntries(h.id, [entry("a")]);
  await flush();
  await h.module.playEntries(h.id, [entry("b")]);
  gate.resolve();
  await old;
  await flush();
  assert.equal(current(h.module).currentEntryId, "b");
  assert.equal(h.core.playCalls, 1);
  assert.deepEqual(released, [resourceKey(ref("a"))]);
  h.module.dispose();
});

test("exit hold drains late load/play and persistence without destroying sessions or accepting new writes", async () => {
  const resolving = deferred<ResolveResult>(), playing = deferred<void>(), saving = deferred<void>();
  let releases = 0, saves = 0;
  const h = harness({ persistence: {
    async load() { return [playlist()]; },
    async save() { saves += 1; await saving.promise; },
  }, resolve: async reference => resourceKey(reference) === resourceKey(ref("slow"))
    ? resolving.promise : available(reference, "title", "r1", () => { releases += 1; }) });
  await h.module.ready;
  await h.module.playPlaylist(h.id, "list");
  h.module.setNote(h.id, "retained draft");
  h.module.seek(h.id, 17);
  await h.module.togglePlay(h.id);
  h.core.nextPlayGate = playing;
  const pendingPlay = h.module.togglePlay(h.id);
  const second = h.module.createInstance()!;
  const pendingLoad = h.module.playEntries(second, [entry("slow")]);
  const queue = current(h.module, h.id).queue;
  const preparing = h.module.holdForExit(1_000);
  assert.equal(h.module.isExitHeld(), true);
  assert.equal(h.core.snapshot().status, "paused");
  assert.equal(h.core.snapshot().currentTime, 17);
  h.module.setNote(h.id, "must not replace draft");
  assert.equal(h.module.createPlaylist("blocked"), null);
  h.module.destroyInstance(h.id);
  assert.equal(h.module.snapshot().instances.length, 2);
  assert.equal(current(h.module, h.id).note, "retained draft");
  await assert.rejects(h.module.playResourceQueue(h.id, {
    entries: [{ id: "blocked", ref: { kind: "local", resourceId: "pkg", itemId: "blocked" }, title: "blocked", availability: "unchecked" }],
    context: { kind: "resource", id: "blocked", name: "blocked" },
  }), /正在准备退出/u);
  h.core.emit({ status: "ended" });
  assert.equal(h.calls.length, 2, "ended cannot start another queue item during exit hold");
  let completed = false;
  void preparing.then(() => { completed = true; });
  resolving.resolve(available(ref("slow"), "slow", "r1", () => { releases += 1; }));
  playing.resolve();
  await Promise.all([pendingLoad, pendingPlay]);
  await flush();
  assert.equal(completed, false, "accepted persistence must settle before readiness");
  assert.ok(saves > 0);
  const heldSaveCount = saves;
  saving.resolve();
  const hold = await preparing;
  await flush();
  assert.equal(saves, heldSaveCount);
  assert.deepEqual(current(h.module, h.id).queue, queue);
  assert.equal(current(h.module, h.id).note, "retained draft");
  assert.equal(h.core.snapshot().currentTime, 17);
  assert.equal(h.core.loads.length, 1);
  assert.equal(h.media.get(second)!.playCalls, 0);
  assert.equal(releases, 1, "the unaccepted late candidate is retired during exit preparation");
  assert.equal(h.calls[0]!.signal.aborted, false, "the accepted source is retained");
  assert.equal(h.calls[1]!.signal.aborted, true, "exit hold invalidates a candidate, not an accepted session");
  hold.release();
  await flush();
  assert.equal(h.module.isExitHeld(), false);
  assert.equal(h.core.snapshot().status, "playing");
  assert.notEqual(h.media.get(second)!.snapshot().status, "playing", "an unaccepted candidate cannot revive on exit cancellation");
  const playCalls = h.core.playCalls;
  hold.release();
  await flush();
  assert.equal(h.core.playCalls, playCalls, "release is idempotent");
  h.module.dispose();
  await h.module.flush();
  assert.equal(releases, 2);
});

test("exit hold timeout and persistence failure preserve accepted sessions while late candidates stay fenced", async () => {
  for (const mode of ["timeout", "persistence"] as const) {
    const resolving = deferred<ResolveResult>();
    let releases = 0;
    const h = harness({
      ...(mode === "persistence" ? { persistence: {
        async load() { return []; }, async save() { throw new Error("disk full"); },
      } } : {}),
      resolve: async reference => mode === "timeout" ? resolving.promise
        : available(reference, "title", "r1", () => { releases += 1; }),
    });
    await h.module.ready;
    if (mode === "persistence") h.module.createPlaylist("retained playlist");
    const pending = h.module.playEntries(h.id, [entry("a")]);
    if (mode === "persistence") { await pending; h.module.seek(h.id, 23); }
    h.module.setNote(h.id, "retained draft");
    const queue = current(h.module, h.id).queue;
    await assert.rejects(h.module.holdForExit(mode === "timeout" ? 20 : 1_000),
      mode === "timeout" ? /退出准备超时/u : /歌单保存失败/u);
    assert.equal(h.module.isExitHeld(), false);
    assert.deepEqual(current(h.module, h.id).queue, queue);
    assert.equal(current(h.module, h.id).note, "retained draft");
    assert.ok(h.calls.every(call => call.signal.aborted === (mode === "timeout")), "only the unaccepted candidate is invalidated; an accepted source stays owned");
    assert.equal(releases, 0);
    assert.equal(h.core.disposeCalls, 0);
    if (mode === "timeout") {
      resolving.resolve(available(ref("a"), "title", "r1", () => { releases += 1; }));
      await pending;
    }
    await flush();
    if (mode === "persistence") assert.equal(h.core.snapshot().status, "playing");
    else assert.notEqual(h.core.snapshot().status, "playing", "a late invalidated candidate must not resume");
    if (mode === "persistence") assert.equal(h.core.snapshot().currentTime, 23);
    h.module.setNote(h.id, "editing restored");
    assert.equal(current(h.module, h.id).note, "editing restored");
    h.module.dispose();
    if (mode === "persistence") await assert.rejects(h.module.flush(), /歌单保存失败/u);
    else await h.module.flush();
    assert.equal(releases, 1);
  }
});

test("play rejection is contained, preserves the loaded track and never fabricates playback history", async () => {
  const h = harness({ initial: [playlist()] });
  h.core.playError = new Error("user gesture required");
  await h.module.playPlaylist(h.id, "list");
  assert.equal(current(h.module).currentEntryId, "a");
  assert.equal(h.calls.length, 1);
  assert.equal(current(h.module).loading, false);
  assert.equal(h.module.snapshot().recent.length, 0);
  assert.match(h.module.snapshot().notice!, /user gesture/);
  h.core.playError = null;
  await h.module.togglePlay(h.id);
  assert.equal(current(h.module).media.status, "playing");
  assert.equal(h.calls.length, 1);
  h.module.dispose();
});

test("pause during resource resolution leaves the eventual source loaded but silent", async () => {
  const gate = deferred<ResolveResult>();
  const h = harness({ resolve: () => gate.promise });
  const play = h.module.playEntries(h.id, [entry("a")]);
  await h.module.togglePlay(h.id);
  gate.resolve(available(ref("a")));
  await play;
  assert.equal(h.core.playCalls, 0);
  assert.equal(current(h.module).loading, false);
  assert.equal(current(h.module).media.status, "paused");
  assert.equal(h.module.snapshot().recent.length, 0);
  await h.module.togglePlay(h.id);
  assert.equal(h.core.playCalls, 1);
  assert.equal(h.module.snapshot().recent.length, 1);
  h.module.dispose();
});

test("pause during a pending load is not undone by ready or autoplay completion", async () => {
  const h = harness();
  const gate = deferred<void>();
  h.core.nextLoadGate = gate;
  const play = h.module.playEntries(h.id, [entry("a")]);
  await flush();
  await h.module.togglePlay(h.id);
  gate.resolve();
  await play;
  assert.equal(h.core.playCalls, 0);
  assert.equal(current(h.module).media.status, "paused");
  assert.equal(h.module.snapshot().recent.length, 0);
  h.module.dispose();
});

test("pause while play promise is pending re-pauses late success without recording history", async () => {
  const h = harness();
  const gate = deferred<void>();
  h.core.nextPlayGate = gate;
  const play = h.module.playEntries(h.id, [entry("a")]);
  await flush();
  await h.module.togglePlay(h.id);
  gate.resolve();
  await play;
  assert.equal(current(h.module).media.status, "paused");
  assert.equal(h.module.snapshot().recent.length, 0);
  h.module.dispose();
});

test("rapid switching aborts old resolution, releases its late lease and cannot play or remember it", async () => {
  const old = deferred<ResolveResult>();
  let released = 0;
  const h = harness({ resolve: (reference) => resourceKey(reference) === resourceKey(ref("a")) ? old.promise : Promise.resolve(available(reference, "new")) });
  const first = h.module.playEntries(h.id, [entry("a")]);
  const second = h.module.playEntries(h.id, [entry("b")]);
  await second;
  old.resolve(available(ref("a"), "old", "r1", () => { released += 1; }));
  await first;
  await flush();
  assert.equal(h.calls[0]!.signal.aborted, true);
  assert.equal(released, 1);
  assert.equal(h.core.loads.length, 1);
  assert.equal(current(h.module).currentEntryId, "b");
  assert.deepEqual(h.module.snapshot().recent.map((item) => item.title), ["new"]);
  h.module.dispose();
});

test("a pending old load cannot delay a new load, and late old completion cannot pause the new source", async () => {
  const gate = deferred<void>();
  const releases: string[] = [];
  const h = harness({ resolve: async (reference) => available(reference, resourceKey(reference), "r1", () => { releases.push(resourceKey(reference)); }) });
  h.core.nextLoadGate = gate;
  const first = h.module.playEntries(h.id, [entry("a")]);
  await flush();
  let newestCompleted = false;
  const second = h.module.playEntries(h.id, [entry("b")]).then(() => { newestCompleted = true; });
  await flush();
  assert.deepEqual(releases, [resourceKey(ref("a"))]);
  assert.equal(h.core.loads.length, 2);
  assert.equal(newestCompleted, true);
  assert.equal(current(h.module).currentEntryId, "b");
  assert.equal(current(h.module).media.status, "playing");
  const pauses = h.core.pauseCalls;
  gate.resolve();
  await Promise.all([first, second]);
  assert.equal(h.core.loads.length, 2);
  assert.equal(h.core.pauseCalls, pauses);
  assert.equal(h.core.playCalls, 1);
  assert.equal(current(h.module).currentEntryId, "b");
  assert.equal(h.module.snapshot().recent.length, 1);
  assert.equal(h.module.snapshot().recent[0]!.title, resourceKey(ref("b")));
  h.module.dispose();
});

test("a pending old play cannot delay new playback, and its late completion cannot pause or remember the old source", async () => {
  const h = harness();
  const gate = deferred<void>();
  h.core.nextPlayGate = gate;
  const first = h.module.playEntries(h.id, [entry("a")]);
  await flush();
  let newestCompleted = false;
  const second = h.module.playEntries(h.id, [entry("b")]).then(() => { newestCompleted = true; });
  await flush();
  assert.equal(h.core.loads.length, 2);
  assert.equal(newestCompleted, true);
  assert.equal(current(h.module).currentEntryId, "b");
  assert.equal(current(h.module).media.status, "playing");
  const pauses = h.core.pauseCalls;
  gate.resolve();
  await Promise.all([first, second]);
  assert.equal(h.core.pauseCalls, pauses);
  assert.equal(current(h.module).currentEntryId, "b");
  assert.equal(current(h.module).media.status, "playing");
  assert.equal(h.module.snapshot().recent.length, 1);
  assert.equal(resourceKey(h.module.snapshot().recent[0]!.ref), resourceKey(ref("b")));
  h.module.dispose();
});

test("late rejection of a superseded load or play cannot poison the newest source or notice", async () => {
  for (const operation of ["load", "play"] as const) {
    const h = harness();
    const gate = deferred<void>();
    if (operation === "load") h.core.nextLoadGate = gate;
    else h.core.nextPlayGate = gate;
    const first = h.module.playEntries(h.id, [entry("a")]);
    await flush();
    await h.module.playEntries(h.id, [entry("b")]);
    const pauses = h.core.pauseCalls;
    gate.reject(new Error(`superseded ${operation} rejected`));
    await first;
    assert.equal(current(h.module).currentEntryId, "b");
    assert.equal(current(h.module).media.status, "playing");
    assert.equal(current(h.module).message, null);
    assert.equal(h.module.snapshot().notice, null);
    assert.equal(h.core.pauseCalls, pauses);
    assert.equal(h.module.snapshot().recent.length, 1);
    h.module.dispose();
  }
});

test("sequence advances on ended and stops at the end; manual previous selects the preceding item", async () => {
  const h = harness({ initial: [playlist("list", [entry("a"), entry("b")])] });
  await h.module.playPlaylist(h.id, "list");
  h.core.end();
  await flush();
  assert.equal(current(h.module).currentEntryId, "b");
  h.core.end();
  await flush();
  assert.equal(h.calls.length, 2);
  assert.equal(current(h.module).media.status, "ended");
  await h.module.previous(h.id);
  assert.equal(current(h.module).currentEntryId, "a");
  h.module.dispose();
});

test("repeat-all wraps; repeat-one repeats only automatic ended and manual next still advances", async () => {
  const h = harness({ initial: [playlist("list", [entry("a"), entry("b")])] });
  h.module.repeat(h.id, "one");
  await h.module.playPlaylist(h.id, "list");
  h.core.end();
  await flush();
  assert.equal(current(h.module).currentEntryId, "a");
  assert.equal(h.calls.length, 2);
  await h.module.next(h.id);
  assert.equal(current(h.module).currentEntryId, "b");
  h.module.repeat(h.id, "all");
  h.core.end();
  await flush();
  assert.equal(current(h.module).currentEntryId, "a");
  await h.module.previous(h.id);
  assert.equal(current(h.module).currentEntryId, "b");
  h.module.dispose();
});

test("repeat-one revalidation becoming invalid scans each remaining candidate once, then stops", async () => {
  let missing = false;
  const h = harness({ initial: [playlist()], resolve: async (reference) => missing ? { status: "invalid", message: "gone" } : available(reference) });
  h.module.repeat(h.id, "one");
  await h.module.playPlaylist(h.id, "list", "c");
  missing = true;
  h.core.end();
  await flush();
  assert.equal(h.calls.length, 4);
  assert.equal(current(h.module).currentEntryId, "c", "the accepted source remains explanatory history after failed revalidation");
  assert.equal(current(h.module).media.status, "ended");
  assert.equal(current(h.module).loading, false);
  h.module.dispose();
});

test("removing the current queue item starts its successor and never edits the playlist", async () => {
  const h = harness({ initial: [playlist()] });
  await h.module.playPlaylist(h.id, "list");
  h.module.removeQueueEntry(h.id, "a");
  await flush();
  assert.equal(current(h.module).currentEntryId, "b");
  assert.equal(current(h.module).media.status, "playing");
  assert.equal(h.module.snapshot().playlists[0]!.entries.length, 3);
  h.module.removeQueueEntry(h.id, "c");
  assert.equal(h.core.loads.length, 2);
  h.module.removeQueueEntry(h.id, "b");
  assert.equal(current(h.module).current, null);
  assert.equal(current(h.module).queue.length, 0);
  h.module.dispose();
});

test("loaded persistence is bounded, repairs duplicate IDs, retains empty playlists and strips source credentials", async () => {
  const secret = { url: "secret-url", bytes: [1, 2], source: { token: "secret-token" }, note: "secret-note" };
  const dirty = [
    { id: "same", name: " ", entries: [] },
    { id: "same", name: "n".repeat(100), entries: [
      { ...entry("dup", "one"), ...secret, ref: { ...ref("one"), url: "secret-ref" } },
      { ...entry("dup", "two"), cover: "blob:secret-cover" },
      { ...entry("third", "one") },
      { id: "bad", ref: { kind: "local", resourceId: "x" }, title: "bad" },
      null,
    ] },
  ];
  const saved: Playlist[][] = [];
  const h = harness({ persistence: { load: async () => dirty as unknown as Playlist[], save: async (value) => { saved.push(value); } } });
  await h.module.ready;
  const lists = h.module.snapshot().playlists;
  assert.equal(lists.length, 2);
  assert.notEqual(lists[0]!.id, lists[1]!.id);
  assert.equal(lists[0]!.entries.length, 0);
  assert.equal(lists[0]!.name, "未命名歌单");
  assert.equal(lists[1]!.name.length, 80);
  assert.equal(lists[1]!.entries.length, 2);
  assert.notEqual(lists[1]!.entries[0]!.id, lists[1]!.entries[1]!.id);
  h.module.renamePlaylist(lists[1]!.id, "safe");
  await flush();
  assert.equal(JSON.stringify(saved).includes("secret"), false);
  assert.equal(h.calls.length, 0);
  h.module.dispose();
});

test("persisted collection limits are enforced before any resource resolution", async () => {
  const excessive = Array.from({ length: 110 }, (_, list) => playlist(`p${list}`,
    Array.from({ length: 1002 }, (_, item) => entry(`e${item}`, `resource-${list}-${item}`))));
  const h = harness({ persistence: { load: async () => excessive, save: async () => undefined } });
  await h.module.ready;
  const lists = h.module.snapshot().playlists;
  assert.equal(lists.length, 100);
  assert.equal(lists[0]!.entries.length, 1000);
  assert.equal(lists.reduce((sum, item) => sum + item.entries.length, 0), 10000);
  assert.equal(h.calls.length, 0);
  h.module.dispose();
});

test("asynchronous persistence is serialized and recovers after a rejected save", async () => {
  const gate = deferred<void>();
  const saved: Playlist[][] = [];
  const h = harness({ persistence: {
    load: async () => [],
    async save(value) { saved.push(value); if (saved.length === 1) await gate.promise; },
  } });
  await h.module.ready;
  const id = h.module.createPlaylist("first")!;
  h.module.renamePlaylist(id, "second");
  h.module.renamePlaylist(id, "third");
  await flush();
  assert.equal(saved.length, 1);
  gate.reject(new Error("disk unavailable"));
  await flush();
  assert.deepEqual(saved.map((value) => value[0]!.name), ["first", "second", "third"]);
  assert.match(h.module.snapshot().notice!, /保存失败/);
  assert.equal(h.module.snapshot().playlists[0]!.name, "third");
  h.module.dispose();
});

test("edits made before hydration merge with loaded playlists without losing creations, renames or deletions", async () => {
  const load = deferred<Playlist[]>();
  const saved: Playlist[][] = [];
  const h = harness({ initial: [playlist("rename"), playlist("delete")], persistence: {
    load: () => load.promise, save: async (value) => { saved.push(value); },
  } });
  h.module.renamePlaylist("rename", "local edit");
  h.module.deletePlaylist("delete");
  const created = h.module.createPlaylist("local creation")!;
  load.resolve([playlist("rename"), playlist("delete"), playlist("untouched")]);
  await h.module.ready;
  await flush();
  const lists = h.module.snapshot().playlists;
  assert.equal(lists.length, 3);
  assert.equal(lists.find((item) => item.id === "rename")!.name, "local edit");
  assert.ok(lists.some((item) => item.id === created));
  assert.ok(lists.some((item) => item.id === "untouched"));
  assert.equal(lists.some((item) => item.id === "delete"), false);
  assert.equal(saved.length, 1);
  assert.deepEqual(saved[0]!, lists);
  h.module.dispose();
});

test("unavailable or malformed persistence never prevents independent playback", async () => {
  for (const failure of [new Error("storage denied"), { malicious: "not an array" }]) {
    const h = harness({ initial: [playlist()], persistence: {
      async load() { if (failure instanceof Error) throw failure; return failure as unknown as Playlist[]; },
      async save() { throw new Error("read only"); },
    } });
    await h.module.ready;
    assert.equal(h.module.snapshot().playlists.length, 1);
    assert.match(h.module.snapshot().notice!, /加载失败/);
    await h.module.playPlaylist(h.id, "list");
    assert.equal(current(h.module).media.status, "playing");
    h.module.dispose();
  }
});

test("public UI failures become messages instead of uncaught throws or rejected promises", async () => {
  const h = harness({ initial: [playlist()] });
  h.module.subscribe(() => { throw new Error("projection failed"); });
  h.module.setMode(h.id, "invalid" as never);
  h.module.setNote("missing", "draft");
  h.module.seek(h.id, Number.NaN);
  h.module.rate(h.id, 99);
  h.module.renamePlaylist("missing", "name");
  h.module.addToPlaylist("missing", []);
  h.module.removeFromPlaylist("list", "missing");
  h.module.moveQueueEntry(h.id, "missing", 1);
  await h.module.playPlaylist(h.id, "missing");
  await h.module.playEntries(h.id, []);
  await h.module.next("missing");
  await h.module.previous("missing");
  await h.module.togglePlay("missing");
  h.core.controlError = new Error("media control unavailable");
  h.module.seek(h.id, 1);
  h.module.volume(h.id, 0.5);
  h.module.mute(h.id);
  h.module.rate(h.id, 1);
  h.module.attach(h.id, null, false);
  assert.equal(h.module.snapshot().notice, "media control unavailable");
  h.module.dispose();
});

test("destroy and dispose abort pending resolutions and release their late results once", async () => {
  const gate = deferred<ResolveResult>();
  let releases = 0;
  const h = harness({ resolve: () => gate.promise });
  const second = h.module.createInstance()!;
  const open = h.module.playEntries(second, [entry("a")]);
  h.module.destroyInstance(second);
  assert.equal(h.calls[0]!.signal.aborted, true);
  gate.resolve(available(ref("a"), "late", "r1", () => { releases += 1; }));
  await open;
  await flush();
  assert.equal(releases, 1);
  assert.equal(h.media.get(second)!.loads.length, 0);
  h.module.dispose();
  h.module.dispose();
  assert.equal(h.core.disposeCalls, 1);
  assert.equal(h.media.get(second)!.disposeCalls, 1);
});

test("resource queue preserves the authoritative folder snapshot and passes its instance owner", async () => {
  const owners: string[] = [];
  const h = harness({ resolve: async (reference, _signal, instanceId) => {
    owners.push(instanceId); return available(reference);
  } });
  const entries = ["2", "10"].map(id => ({ ...entry(id), ref: { kind: "local" as const, resourceId: id, itemId: `item-${id}` } }));
  await h.module.playResourceQueue(h.id, { entries, startEntryId: "10", context: { kind: "folder", id: "parent-snapshot-1", name: "直接父目录" } });
  entries.reverse();
  assert.deepEqual(current(h.module).queue.map(item => item.id), ["2", "10"]);
  assert.equal(current(h.module).context?.kind, "folder");
  assert.equal(current(h.module).currentEntryId, "10");
  assert.deepEqual(owners, [h.id]);
  await assert.rejects(h.module.playResourceQueue(h.id, { entries: [entry("preview")], context: { kind: "resource", id: "bad", name: "bad" } }));
  h.module.dispose();
  await h.module.flush();
});

test("mismatched resource identities never reach a decoder and release their lease", async () => {
  let releases = 0;
  const h = harness({ resolve: async () => available(ref("another-resource"), "wrong", "1", () => { releases += 1; }) });
  await h.module.playEntries(h.id, [entry("requested")]);
  await h.module.flush();
  assert.equal(h.core.loads.length, 0);
  assert.equal(releases, 1);
  assert.equal(current(h.module).queue[0]?.availability, "unavailable");
  h.module.dispose();
});

test("a stale projection detach cannot reclaim the same player's newer display", () => {
  const h = harness();
  const first = {} as HTMLElement, second = {} as HTMLElement;
  h.module.attach(h.id, first, true, "old-view");
  h.module.attach(h.id, second, true, "new-view");
  h.module.attach(h.id, null, false, "old-view");
  assert.equal(h.core.attachments.length, 2);
  assert.equal(h.core.attachments.at(-1)?.target, second);
  h.module.attach(h.id, null, false, "new-view");
  assert.equal(h.core.attachments.at(-1)?.target, null);
  h.module.dispose();
});

test("failed lease releases retain cleanup ownership and flush retries after explicit destruction", async () => {
  let releases = 0;
  const h = harness({ resolve: async reference => available(reference, "track", "1", () => {
    releases += 1;
    if (releases === 1) throw new Error("temporary cleanup failure");
  }) });
  await h.module.playEntries(h.id, [entry("source")]);
  h.module.destroyInstance(h.id);
  await h.module.flush();
  assert.equal(releases, 2);
  assert.equal(h.module.snapshot().instances.length, 0);
  h.module.dispose();
});

test("trusted layout restoration creates only bounded empty sessions and is idempotent", async () => {
  const h = harness();
  const active = h.module.snapshot().activeInstanceId;
  assert.equal(h.module.restoreInstance("saved-instance-1"), true);
  assert.equal(h.module.restoreInstance("saved-instance-1"), true);
  const restored = current(h.module, "saved-instance-1");
  assert.equal(h.module.snapshot().instances.length, 2);
  assert.equal(h.module.snapshot().activeInstanceId, active);
  assert.equal(restored.current, null);
  assert.deepEqual(restored.queue, []);
  assert.equal(restored.note, "");
  assert.equal(restored.media.status, "idle");
  assert.equal(h.calls.length, 0);
  assert.equal(h.media.get("saved-instance-1")?.loads.length, 0);
  assert.equal(h.module.restoreInstance("../outside"), false);
  assert.equal(h.module.restoreInstance("x".repeat(129)), false);
  assert.equal(h.module.snapshot().instances.length, 2);
  assert.equal(h.module.restoreInstance("saved-instance-2"), true);
  assert.equal(h.module.restoreInstance("saved-instance-3"), true);
  assert.equal(h.module.restoreInstance("saved-instance-4"), true);
  assert.equal(h.module.restoreInstance("saved-instance-5"), false);
  assert.equal(h.module.restoreInstance("saved-instance-1"), true, "existing owner sessions remain valid at capacity");
  assert.equal(h.media.size, 5);
  h.module.dispose();
  await h.module.flush();
});

test("cold layout restoration can recover five saved IDs without an implicit extra player", () => {
  let created = 0;
  const module = createMultimediaModule({ initialInstance: false,
    createMedia: () => { created += 1; return new FakeMedia(); },
    text: { create: () => ({ getText: () => "", replaceText: text => text }) },
    resources: { resolve: async () => ({ status: "unavailable", message: "not requested" }) },
  });
  assert.equal(module.snapshot().instances.length, 0);
  for (let index = 6; index <= 10; index += 1) assert.equal(module.restoreInstance(`multimedia-instance-${index}`), true);
  assert.equal(module.snapshot().instances.length, 5);
  assert.equal(created, 5);
  assert.equal(module.createInstance(), null);
  module.dispose();
});
