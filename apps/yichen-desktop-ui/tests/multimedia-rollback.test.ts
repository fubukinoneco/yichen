import assert from "node:assert/strict";
import test from "node:test";
import { createMultimediaModule } from "../src/modules/multimedia/module/multimedia-module.js";
import { resourceKey, type MediaPort, type MediaSnapshot, type MediaSource, type PlaylistEntry, type ResourceRef, type ResolveResult } from "../src/modules/multimedia/contracts.js";
import { ResourceUseAcceptanceUnknownError } from "../src/platform/resource-use.js";

function deferred<T>() {
  let resolve!: (value: T) => void, reject!: (error: unknown) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}
const tick = () => new Promise<void>(resolve => setImmediate(resolve));
const entry = (id: string): PlaylistEntry => ({ id, ref: { kind: "local", resourceId: "1", itemId: id }, title: id, availability: "unchecked" });

class Decoder implements MediaPort {
  state: MediaSnapshot = { status: "idle", currentTime: 0, duration: 120, rate: 1, volume: 1, muted: false, picture: "absent", width: 0, height: 0, error: null };
  readonly listeners = new Set<(state: MediaSnapshot) => void>();
  readonly loads: string[] = [];
  readonly failures = new Set<string>();
  readonly gates = new Map<string, ReturnType<typeof deferred<void>>>();
  source = "";
  generation = 0;
  disposed = false;
  seekFailure = false;
  update(patch: Partial<MediaSnapshot>) { this.state = { ...this.state, ...patch }; for (const listener of this.listeners) listener(this.snapshot()); }
  async load(source: MediaSource) {
    const generation = ++this.generation;
    this.source = source.displayName ?? ""; this.loads.push(this.source);
    const selected = this.source;
    this.update({ status: "loading", currentTime: 0 });
    await this.gates.get(selected)?.promise;
    if (this.disposed || generation !== this.generation) return;
    if (this.failures.has(selected)) { this.update({ status: "error", error: "decode_failed" }); throw new Error("decode_failed"); }
    this.update({ status: "ready", error: null });
  }
  async play() { this.update({ status: "playing" }); }
  pause() { if (this.state.status === "playing" || this.state.status === "ready") this.update({ status: "paused" }); }
  seek(currentTime: number) { if (this.seekFailure) throw new Error("invalid_seek"); this.update({ currentTime }); }
  setVolume(volume: number) { this.update({ volume }); }
  setMuted(muted: boolean) { this.update({ muted }); }
  setRate(rate: number) { this.update({ rate }); }
  snapshot() { return { ...this.state }; }
  subscribe(listener: (snapshot: MediaSnapshot) => void) { this.listeners.add(listener); return () => { this.listeners.delete(listener); }; }
  attach() {}
  dispose() { this.disposed = true; this.generation++; this.listeners.clear(); }
}

function harness() {
  const players = new Map<string, Decoder>(), released: string[] = [], accepted: string[] = [];
  let resolveOverride: ((ref: ResourceRef) => Promise<ResolveResult>) | null = null;
  const acceptors = new Map<string, () => Promise<void>>();
  const available = (ref: ResourceRef): ResolveResult => {
    const id = ref.kind === "local" ? ref.itemId : resourceKey(ref);
    return { status: "available", resource: { ref, title: id, revision: `source-${id}` },
      source: { kind: "bytes", bytes: Uint8Array.of(1), mimeType: "audio/wav", displayName: id },
      accept: async () => { accepted.push(id); await acceptors.get(id)?.(); }, release: () => { released.push(id); } };
  };
  const module = createMultimediaModule({ createMedia(id) { const player = new Decoder(); players.set(id, player); return player; },
    text: { create: () => ({ getText: () => "", replaceText: value => value }) },
    resources: { resolve: ref => resolveOverride ? resolveOverride(ref) : Promise.resolve(available(ref)) } });
  const id = module.snapshot().activeInstanceId, core = players.get(id)!;
  const current = () => module.snapshot().instances.find(instance => instance.id === id)!;
  const use = (items: string[], start = items[0]!) => module.playResourceQueue(id, { entries: items.map(entry), startEntryId: start,
    context: { kind: "folder", id: items.join(","), name: items.join(",") } });
  return { module, id, core, players, released, accepted, acceptors, available, use, current,
    resolver: (resolve: typeof resolveOverride) => { resolveOverride = resolve; } };
}

test("prepare failure preserves the accepted decoder, queue, position and lease", async () => {
  const h = harness();
  try {
    await h.use(["a", "c"]); h.core.seek(24);
    const gate = deferred<ResolveResult>(); h.resolver(() => gate.promise);
    const pending = h.use(["b"]); await tick();
    assert.equal(h.current().current?.title, "a"); assert.deepEqual(h.current().queue.map(item => item.id), ["a", "c"]);
    assert.equal(h.current().media.status, "playing"); h.core.update({ currentTime: 25 });
    assert.deepEqual(h.core.loads, ["a"]); assert.deepEqual(h.released, []);
    gate.resolve({ status: "unavailable", message: "provider_offline" });
    await assert.rejects(pending, /provider_offline/);
    assert.equal(h.current().media.currentTime, 25); assert.equal(h.current().context?.id, "a,c");
    assert.deepEqual(h.released, []);
  } finally { h.module.dispose(); await h.module.flush(); }
});

test("a cut source failure reloads the same decoder and accepted checkpoint without reaccepting it", async () => {
  const h = harness();
  try {
    await h.use(["a", "c"]); h.module.seek(h.id, 23); h.module.volume(h.id, 0.4); h.module.rate(h.id, 1.5);
    h.core.failures.add("b"); await assert.rejects(h.use(["b"]), /decode_failed/);
    assert.deepEqual(h.core.loads, ["a", "b", "a"]);
    assert.equal(h.players.size, 1); assert.equal(h.current().current?.revision, "source-a");
    assert.equal(h.current().media.currentTime, 23); assert.equal(h.current().media.volume, 0.4); assert.equal(h.current().media.rate, 1.5);
    assert.equal(h.current().media.status, "playing"); assert.deepEqual(h.accepted, ["a"]);
    assert.deepEqual(h.current().queue.map(item => item.id), ["a", "c"]); assert.deepEqual(h.released, ["b"]);
    assert.match(h.current().message!, /已恢复原媒体/);
  } finally { h.module.dispose(); await h.module.flush(); }
});

test("a pause issued while the accepted decoder reloads is not overwritten by rollback", async () => {
  const h = harness();
  const recovery = deferred<void>();
  try {
    await h.use(["a", "c"]);
    h.module.seek(h.id, 23);
    h.core.failures.add("b");
    h.core.gates.set("a", recovery);
    const rejection = assert.rejects(h.use(["b"]), /decode_failed/);
    await tick();
    assert.deepEqual(h.core.loads, ["a", "b", "a"]);
    assert.equal(h.current().loading, true);
    await h.module.togglePlay(h.id);
    assert.equal(h.current().desiredPlaying, false);
    recovery.resolve();
    await rejection;
    assert.equal(h.current().desiredPlaying, false);
    assert.equal(h.current().media.status, "paused");
    assert.deepEqual(h.current().queue.map(item => item.id), ["a", "c"]);
    assert.equal(h.current().media.currentTime, 23);
    assert.deepEqual(h.accepted, ["a"]);
    assert.deepEqual(h.released, ["b"]);
  } finally {
    recovery.resolve();
    h.module.dispose();
    await h.module.flush();
  }
});

test("decoder readiness is not commit: old lease and facts survive until the exact acceptance", async () => {
  const h = harness();
  try {
    await h.use(["a"]);
    const gate = deferred<void>(); h.acceptors.set("b", () => gate.promise);
    const pending = h.use(["b"]); await tick();
    assert.equal(h.core.source, "b"); assert.equal(h.current().current?.title, "a"); assert.deepEqual(h.released, []);
    gate.resolve(); await pending; await tick();
    assert.equal(h.current().current?.title, "b"); assert.deepEqual(h.released, ["a"]);
  } finally { h.module.dispose(); await h.module.flush(); }
});

test("unknown acceptance stops candidate scanning and restores the prior source without inventing failure history", async () => {
  const h = harness();
  try {
    await h.use(["a"]); h.core.seek(13);
    h.acceptors.set("b", async () => { throw new ResourceUseAcceptanceUnknownError("use-b", new Error("lost_ack")); });
    await assert.rejects(h.use(["b", "c"]), ResourceUseAcceptanceUnknownError);
    assert.deepEqual(h.core.loads, ["a", "b", "a"]); assert.equal(h.current().current?.title, "a");
    assert.deepEqual(h.accepted, ["a", "b"]); assert.deepEqual(h.released, ["b"]);
    assert.equal(h.current().media.currentTime, 13);
  } finally { h.module.dispose(); await h.module.flush(); }
});

test("a late accept and late decoder completion cannot restore over a newer accepted source", async () => {
  const h = harness();
  try {
    await h.use(["a"]);
    const gate = deferred<void>(); h.acceptors.set("b", () => gate.promise);
    const rejected = h.use(["b"]); const rejection = assert.rejects(rejected);
    await tick(); await h.use(["c"]); gate.resolve(); await rejection; await tick();
    assert.equal(h.current().current?.title, "c"); assert.equal(h.core.source, "c");
    assert.equal(h.core.loads.at(-1), "c"); assert.deepEqual(new Set(h.released), new Set(["a", "b"]));
  } finally { h.module.dispose(); await h.module.flush(); }
});

test("queue edits cancel an in-flight source without rolling the edit back", async () => {
  const h = harness();
  try {
    await h.use(["a", "c"]);
    const gate = deferred<void>(); h.core.gates.set("b", gate);
    const pending = h.use(["b"]); const rejection = assert.rejects(pending); await tick();
    h.module.moveQueueEntry(h.id, "c", -1); await tick(); gate.resolve(); await rejection;
    assert.deepEqual(h.current().queue.map(item => item.id), ["c", "a"]); assert.equal(h.current().current?.title, "a");
    assert.equal(h.core.source, "a");
  } finally { h.module.dispose(); await h.module.flush(); }
});

test("revoked or unseekable prior sources fail closed and keep an explicit explanatory source", async () => {
  for (const reason of ["revoked", "unseekable"] as const) {
    const h = harness();
    try {
      await h.use(["a"]); h.core.seek(10); h.core.failures.add("b");
      if (reason === "revoked") h.core.failures.add("a"); else h.core.seekFailure = true;
      await assert.rejects(h.use(["b"])); await tick();
      assert.equal(h.current().current?.title, "a"); assert.notEqual(h.current().media.status, "playing");
      assert.match(h.current().media.error!, /原媒体未能恢复/); assert.deepEqual(new Set(h.released), new Set(["a", "b"]));
    } finally { h.module.dispose(); await h.module.flush(); }
  }
});

test("view close and five-instance source failure leave the other four streams and instance quota intact", async () => {
  const h = harness();
  try {
    const ids = [h.id, ...Array.from({ length: 4 }, () => h.module.createInstance()!)];
    for (const id of ids) await h.module.playEntries(id, [entry("a")]);
    assert.equal(h.module.createInstance(), null); h.module.attach(h.id, null, false, "closed-view");
    h.core.failures.add("b"); await assert.rejects(h.use(["b"]));
    assert.equal(h.module.snapshot().instances.length, 5); assert.equal(h.players.size, 5);
    assert.ok(h.module.snapshot().instances.every(instance => instance.media.status === "playing"));
  } finally { h.module.dispose(); await h.module.flush(); }
});

test("metadata refresh for the same reference never overwrites another instance's decoder source revision", async () => {
  const h = harness();
  try {
    let sequence = 0;
    h.resolver(async ref => { const result = h.available(ref); if (result.status === "available") result.resource.revision = `source-${++sequence}`; return result; });
    await h.use(["a"]); const second = h.module.createInstance()!; await h.module.playEntries(second, [entry("a")]);
    const instances = h.module.snapshot().instances;
    assert.equal(instances[0]!.current?.revision, "source-1"); assert.equal(instances[1]!.current?.revision, "source-2");
    assert.equal(instances[0]!.queue[0]!.resourceRevision, "source-2", "catalog metadata may refresh, while decoder identity must remain bound");
  } finally { h.module.dispose(); await h.module.flush(); }
});

test("disposal retains the runtime until a late source's release ownership has actually settled", async () => {
  const h = harness(), gate = deferred<ResolveResult>();
  h.resolver(() => gate.promise);
  const pending = h.use(["late"]); const rejection = assert.rejects(pending);
  h.module.dispose();
  let settled = false;
  const flushing = h.module.flush().then(() => { settled = true; });
  await tick(); assert.equal(settled, false);
  gate.resolve(h.available(entry("late").ref));
  await rejection; await flushing;
  assert.deepEqual(h.released, ["late"]); assert.equal(settled, true);
});

test("malformed candidate bytes release their lease without cutting or wedging the accepted source", async () => {
  const h = harness();
  try {
    await h.use(["a"]);
    h.resolver(async ref => {
      const result = h.available(ref);
      if (result.status === "available" && result.source.kind === "bytes") result.source = { ...result.source, bytes: undefined as unknown as Uint8Array };
      return result;
    });
    await assert.rejects(h.use(["b"])); await tick();
    assert.deepEqual(h.core.loads, ["a"]); assert.equal(h.current().loading, false);
    assert.equal(h.current().current?.title, "a"); assert.equal(h.current().media.status, "playing");
    assert.deepEqual(h.released, ["b"]);
  } finally { h.module.dispose(); await h.module.flush(); }
});
