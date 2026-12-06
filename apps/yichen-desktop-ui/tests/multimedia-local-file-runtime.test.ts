import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test, { type TestContext } from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import type {
  CommandEnvelope, MediaSourceOpenResult, ModuleLocalFileMediaSourceOpenRequest, ModuleMediaSourceReleaseRequest,
  ResourceUseModuleOpenResult, ResourceUseModuleOpenTicket, ResourceUseSnapshot,
} from "../../../.tmp/yichen-contracts/index.js";
import type { PlaylistEntry } from "../src/modules/multimedia/contracts.js";
import type { LocalFileMediaSeed } from "../src/platform/local-file-media.js";
import {
  configureMultimediaRuntimeOwner, flushDesktopMultimedia, getDesktopMultimediaRuntime,
  openMultimediaLocalFile, openMultimediaResourceTicket, setMultimediaProjectionHost,
} from "../src/platform/multimedia-runtime.js";

const { JSDOM } = createRequire(import.meta.url)("jsdom");
const seed = (id: string): LocalFileMediaSeed => ({ view: { view_ref: "a".repeat(64), page_generation: 1 },
  entry_ref: id.repeat(64), expected_revision: "e".repeat(64), kind: "audio" });
const source = (id: string, name = `${id}.wav`): MediaSourceOpenResult => ({ source_id: id,
  url: `http://yichen-media.localhost/${id}`, display_name: name, mime_type: "audio/wav", size_bytes: 128,
  content_fingerprint: null, expires_at_unix_ms: Date.now() + 60_000 });
function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>(yes => { resolve = yes; });
  return { promise, resolve };
}

async function harness(t: TestContext) {
  const dom = new JSDOM("<!doctype html><body></body>", { url: "https://fixture.invalid/" });
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({ window: dom.window, document: dom.window.document, HTMLElement: dom.window.HTMLElement })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  }
  const opens: ModuleLocalFileMediaSourceOpenRequest[] = [], releases: ModuleMediaSourceReleaseRequest[] = [];
  const loads: string[] = [], decodeFailures = new Set<string>();
  const io: { open: ((request: ModuleLocalFileMediaSourceOpenRequest) => Promise<MediaSourceOpenResult>) | null;
    ticket: ResourceUseModuleOpenTicket | null } = { open: null, ticket: null };
  Object.defineProperties(dom.window.HTMLMediaElement.prototype, {
    load: { configurable: true, value(this: HTMLMediaElement) {
      if (!this.getAttribute("src")) return;
      loads.push(this.src);
      if (decodeFailures.has(this.src)) throw new Error("decode_failed");
      Object.defineProperties(this, { readyState: { configurable: true, value: 3 }, duration: { configurable: true, value: 120 } });
      this.currentTime = 0;
      this.dispatchEvent(new dom.window.Event("loadedmetadata"));
      this.dispatchEvent(new dom.window.Event("canplay"));
    } },
    play: { configurable: true, async value(this: HTMLMediaElement) { this.dispatchEvent(new dom.window.Event("playing")); } },
    pause: { configurable: true, value(this: HTMLMediaElement) { this.dispatchEvent(new dom.window.Event("pause")); } },
  });
  Object.defineProperty(dom.window.HTMLCanvasElement.prototype, "getContext", { configurable: true, value: () => null });
  let lastUuid = "";
  const randomUUID = crypto.randomUUID.bind(crypto);
  const uuidSpy = t.mock.method(crypto, "randomUUID", () => { const id = randomUUID(); lastUuid = id; return id; });
  mockIPC(async (command, input) => {
    const request = (input as { request: CommandEnvelope<unknown> }).request;
    let data: unknown;
    if (command === "multimedia_playlists_load") {
      data = { schema_version: 1, revision: 0, playlists: [] };
    } else if (command === "media_source_open_module_local_file") {
      const payload = request.payload as ModuleLocalFileMediaSourceOpenRequest;
      opens.push(payload);
      data = io.open ? await io.open(payload) : source(`local-${opens.length}`, `${payload.entry_ref[0]}.wav`);
    } else if (command === "resource_manager_use_module_media_release") {
      const payload = request.payload as ModuleMediaSourceReleaseRequest;
      releases.push(payload);
      data = { source_id: payload.source_id, released: true };
    } else if (command === "resource_manager_use_module_media_open") {
      data = { source: source("resource-source"), lyrics_lrc: null, lyrics_tlrc: null, danmaku_cid: null };
    } else if (command === "resource_manager_use_module_open_result") {
      const ticket = io.ticket!;
      data = { contract_version: 1, use_id: ticket.use_id, target: { kind: "local", resource_id: 1, item_id: "track" },
        pipeline_id: "resource.local.music/v1", route: "module", capabilities: ["open", "play"], phase: "completed",
        module_open_ticket: ticket, module_open_result: (request.payload as { result: ResourceUseModuleOpenResult }).result,
        component_id: null, tool_id: null, instance_id: null, created_instance: false, browser_instance_id: null,
        component_command_id: null, module_id: "system.multimedia", error_code: null, created_at_unix_ms: 1, updated_at_unix_ms: 2,
      } satisfies ResourceUseSnapshot;
    } else throw new Error(`unexpected native command: ${command}`);
    return { protocol_version: request.protocol_version, trace: request.trace, command_id: request.command_id,
      outcome: { status: "succeeded", data } };
  });
  configureMultimediaRuntimeOwner("person", "workspace");
  let unhost = setMultimediaProjectionHost(async () => undefined);
  const project = (host: Parameters<typeof setMultimediaProjectionHost>[0] = async () => undefined) => {
    unhost(); unhost = setMultimediaProjectionHost(host);
  };
  const runtime = getDesktopMultimediaRuntime();
  await runtime.module.ready;
  const current = (id = runtime.module.snapshot().activeInstanceId) => runtime.module.snapshot().instances.find(instance => instance.id === id)!;
  const latestEntry = (): PlaylistEntry => {
    assert.ok(lastUuid);
    const id = `local-file-${lastUuid}`;
    return { id, ref: { kind: "preview", id }, title: id, availability: "unchecked" };
  };
  return { runtime, opens, releases, loads, decodeFailures, io, current, latestEntry,
    async assertRetired(instanceId: string, entry: PlaylistEntry) {
      const count = opens.length, accepted = current(instanceId).current;
      const cancelled = new Error("projection_cancelled");
      // Hold the real caller's opening boundary so the probe's loading publication cannot hide a missing finally prune.
      project(async () => {
        await runtime.module.playEntries(instanceId, [entry], entry.id);
        assert.equal(opens.length, count, "a retired preview must not reach native I/O");
        assert.deepEqual(current(instanceId).current, accepted);
        throw cancelled;
      });
      try { await assert.rejects(openMultimediaLocalFile(seed("f")), error => error === cancelled); }
      finally { project(); }
    },
    async close() {
      unhost();
      configureMultimediaRuntimeOwner(null, null);
      try { await flushDesktopMultimedia(); }
      finally {
        uuidSpy.mock.restore(); clearMocks(); dom.window.close();
        for (const [name, descriptor] of previous) {
          if (descriptor) Object.defineProperty(globalThis, name, descriptor); else Reflect.deleteProperty(globalThis, name);
        }
      }
    },
  };
}

test("the first local file survives the real loading publication before queue commit and reaches native with its captured owner", async t => {
  const h = await harness(t);
  try {
    h.io.open = async request => {
      const loading = h.current(request.instance_id);
      assert.equal(loading.loading, true);
      assert.deepEqual(loading.queue, []);
      assert.equal(loading.current, null);
      return source("first");
    };
    const input = seed("b");
    await openMultimediaLocalFile(input);
    const current = h.current();
    assert.deepEqual(h.opens, [{ ...input, module_id: "system.multimedia", instance_id: current.id,
      expected_person_id: "person", expected_workspace_id: "workspace" }]);
    assert.notEqual(h.opens[0]!.view, input.view);
    assert.equal(current.current?.revision, "first");
    assert.deepEqual(current.current?.ref, h.latestEntry().ref);
    assert.equal(current.queue.length, 1);
    assert.equal(current.media.status, "playing");
    assert.deepEqual(h.loads, [source("first").url]);
  } finally { await h.close(); }
});

test("a successful local replacement immediately retires the old seed and keeps the committed seed replayable", async t => {
  const h = await harness(t);
  try {
    await openMultimediaLocalFile(seed("b"));
    const first = h.current(), oldEntry = first.queue[0]!;
    await openMultimediaLocalFile(seed("c"));
    const next = h.current(), newEntry = next.queue[0]!;
    assert.notEqual(newEntry.id, oldEntry.id);
    assert.equal(next.current?.revision, "local-2");
    await h.assertRetired(next.id, oldEntry);
    await h.runtime.module.playQueueEntry(next.id, newEntry.id);
    assert.deepEqual(h.opens.map(request => request.entry_ref), [seed("b").entry_ref, seed("c").entry_ref, seed("c").entry_ref]);
    assert.deepEqual(h.current().current?.ref, newEntry.ref);
    assert.equal(h.current().media.status, "playing");
    await h.runtime.module.flush();
    assert.deepEqual(h.releases.map(request => request.source_id), ["local-1", "local-2"]);
  } finally { await h.close(); }
});

test("a successful resource-ticket replacement also retires the former local seed at its opening boundary", async t => {
  const h = await harness(t);
  try {
    await openMultimediaLocalFile(seed("b"));
    const first = h.current(), oldEntry = first.queue[0]!;
    const target = { kind: "local", resource_id: 1, item_id: "track" } as const;
    const ticket: ResourceUseModuleOpenTicket = { use_id: "use", ticket_id: "ticket", module_id: "system.multimedia",
      source_id: "source", instance_policy: "existing", requested_instance_id: first.id,
      source: { kind: "media", media_kind: "audio", display_name: "resource.wav", mime_type: "audio/wav", queue: [{ target, title: "resource" }] } };
    h.io.ticket = ticket;
    assert.equal((await openMultimediaResourceTicket(ticket, target)).status, "opened");
    assert.equal(h.current().current?.revision, "resource-source");
    await h.assertRetired(first.id, oldEntry);
    await h.runtime.module.flush();
    assert.deepEqual(h.releases.map(request => request.source_id), ["local-1"]);
  } finally { await h.close(); }
});

for (const failure of ["native", "decoder"] as const) {
  test(`a ${failure} replacement failure preserves the old local media and retires only the candidate seed`, async t => {
    const h = await harness(t);
    try {
      await openMultimediaLocalFile(seed("b"));
      const first = h.current(), oldEntry = first.queue[0]!;
      h.runtime.module.seek(first.id, 21);
      h.io.open = async () => {
        if (failure === "native") throw new Error("native_refused");
        const rejected = source("rejected"); h.decodeFailures.add(rejected.url); return rejected;
      };
      await assert.rejects(openMultimediaLocalFile(seed("c")), /multimedia.local_file_open_unconfirmed/u);
      const candidate = h.latestEntry();
      assert.deepEqual(h.current().queue, first.queue);
      assert.deepEqual(h.current().current, first.current);
      assert.equal(h.current().media.status, "playing");
      assert.equal(h.current().media.currentTime, 21);
      assert.deepEqual(h.loads, failure === "native" ? [source("local-1").url]
        : [source("local-1").url, source("rejected").url, source("local-1").url]);
      await h.assertRetired(first.id, candidate);
      h.io.open = null;
      await h.runtime.module.playQueueEntry(first.id, oldEntry.id);
      assert.equal(h.opens.length, 3, "the accepted local seed must remain usable after a failed replacement");
      assert.equal(h.opens[2]!.entry_ref, seed("b").entry_ref);
      await h.runtime.module.flush();
      assert.deepEqual(h.releases.map(request => request.source_id), failure === "native" ? ["local-1"] : ["rejected", "local-1"]);
    } finally { await h.close(); }
  });
}

test("owner switching cannot reuse the pending seed and releases its late native source under the original owner", async t => {
  const h = await harness(t), entered = deferred<void>(), gate = deferred<MediaSourceOpenResult>();
  h.io.open = async () => { entered.resolve(); return gate.promise; };
  const pending = openMultimediaLocalFile(seed("b"));
  const rejection = assert.rejects(pending, /multimedia\.(?:owner_changed|local_file_open_unconfirmed)/u);
  try {
    await entered.promise;
    const candidate = h.latestEntry(), oldId = h.current().id;
    configureMultimediaRuntimeOwner("next-person", "next-workspace");
    const next = getDesktopMultimediaRuntime();
    await next.module.ready;
    const nextId = next.module.createInstance()!;
    await next.module.playEntries(nextId, [candidate], candidate.id);
    assert.equal(h.opens.length, 1);
    assert.equal(next.module.snapshot().instances[0]!.current, null);
    gate.resolve(source("late-owner"));
    await rejection;
    await flushDesktopMultimedia();
    assert.deepEqual(h.releases, [{ module_id: "system.multimedia", workspace_id: "workspace", instance_id: oldId, source_id: "late-owner" }]);
    assert.deepEqual(h.loads, []);
  } finally { gate.resolve(source("late-owner")); await rejection; await h.close(); }
});

test("instance disappearance prunes accepted and pending seeds even while opening and a reused id cannot recover them", async t => {
  const h = await harness(t), entered = deferred<void>(), gate = deferred<MediaSourceOpenResult>();
  let rejection: Promise<void> | null = null;
  try {
    await openMultimediaLocalFile(seed("b"));
    const first = h.current(), oldEntry = first.queue[0]!;
    h.io.open = async () => { entered.resolve(); return gate.promise; };
    rejection = assert.rejects(openMultimediaLocalFile(seed("c")), /multimedia.local_file_open_unconfirmed/u);
    await entered.promise;
    const candidate = h.latestEntry();
    h.runtime.module.destroyInstance(first.id);
    assert.equal(h.runtime.module.restoreInstance(first.id), true);
    for (const entry of [oldEntry, candidate]) await h.runtime.module.playEntries(first.id, [entry], entry.id);
    assert.equal(h.opens.length, 2, "neither seed may survive instance destruction just because its caller is still opening");
    assert.equal(h.current(first.id).current, null);
    gate.resolve(source("late-instance"));
    await rejection;
    await h.runtime.module.flush();
    assert.deepEqual(h.releases.map(request => request.source_id), ["local-1", "late-instance"]);
    assert.ok(h.releases.every(request => request.workspace_id === "workspace" && request.instance_id === first.id));
    assert.deepEqual(h.loads, [source("local-1").url]);
  } finally { gate.resolve(source("late-instance")); await rejection; await h.close(); }
});
