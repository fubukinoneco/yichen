import assert from "node:assert/strict";
import test from "node:test";
import { build } from "esbuild";
import { fileURLToPath } from "node:url";

const built = await build({ stdin: { contents: `
  export { MusicPlayerController } from "./components/system/yichen.music_player/frontend/controller.ts";
  export { VideoPlayerController } from "./components/system/yichen.video_player/frontend/video-player-controller.ts";
  export { FakeMusicRuntime, FakeMediaHandle, FakeScheduler, createFakePorts } from "./apps/yichen-desktop-ui/tests/music-player-test-support.ts";
  export { canonicalFileOpenFailure } from "./apps/yichen-desktop-ui/src/components/canonical-file-media-entry.ts";
  export { canonicalFileOpenFailure as musicCanonicalFileOpenFailure } from "./apps/yichen-desktop-ui/src/components/component-standard-tools/music.ts";
  export { canonicalFileOpenFailure as videoCanonicalFileOpenFailure } from "./apps/yichen-desktop-ui/src/components/component-standard-tools/video.ts";
`, resolveDir: fileURLToPath(new URL("../../../", import.meta.url)), loader: "ts" },
  bundle: true, write: false, format: "esm", platform: "node", target: "es2022", jsx: "automatic", loader: { ".css": "empty" } });
const { MusicPlayerController, VideoPlayerController, FakeMusicRuntime, FakeMediaHandle, FakeScheduler,
  createFakePorts, canonicalFileOpenFailure, musicCanonicalFileOpenFailure, videoCanonicalFileOpenFailure } = await import(`data:text/javascript;base64,${Buffer.from(built.outputFiles[0].text).toString("base64")}`);
const seed = kind => ({ call_id: "original-canonical-call", directory_ref: "a".repeat(64), cursor: "b".repeat(64),
  entry_ref: "c".repeat(64), expected_revision: "original-file-revision", kind });
const source = kind => ({ sourceId: `${kind}-canonical-source`, url: `http://yichen-media.localhost/${kind}-canonical-source`,
  displayName: kind === "audio" ? "original.mp3" : "original.mp4", mimeType: kind === "audio" ? "audio/mpeg" : "video/mp4",
  sizeBytes: 1024, contentFingerprint: "d".repeat(64) });
const deferred = () => { let resolve; const promise = new Promise(accept => { resolve = accept; }); return { promise, resolve }; };
const forbidden = async () => assert.fail("canonical file must not become a picker or network-provider request");

async function music(openCanonicalFile) {
  const fixture = createFakePorts();
  const controller = new MusicPlayerController(new FakeMusicRuntime(), {
    ...fixture.ports, openMediaSource: forbidden, openNetworkSource: forbidden,
    ...(openCanonicalFile ? { openCanonicalFile } : {}),
  });
  const projection = controller.acquireProjectionLease();
  await controller.start();
  return { controller, projection, fixture };
}

async function video(openCanonicalFile, annotations) {
  const runtime = new FakeMusicRuntime();
  Object.defineProperty(runtime, "componentId", { value: "yichen.video_player" });
  Object.defineProperty(runtime, "instanceId", { value: "video-instance-01" });
  const fixture = createFakePorts(), handle = new FakeMediaHandle(), released = [];
  const controller = new VideoPlayerController(runtime, {
    selectVideo: forbidden, releasePickerReferences: forbidden, openMediaSource: forbidden, openNetworkVideo: forbidden,
    ...(openCanonicalFile ? { openCanonicalFile } : {}),
    releaseMediaSource: async id => { released.push(id); }, fetchDanmaku: async () => [],
    annotations: annotations ?? { list: async () => ({ records: [], next_cursor: null }), upsert: forbidden, deleteRecord: forbidden },
    createNoteBuffer: fixture.ports.createNoteBuffer, createRequestId: () => "original-note-call",
    notify: () => {}, scheduler: new FakeScheduler(),
  });
  const projection = controller.acquireProjectionLease();
  await controller.start();
  controller.attachSurface({ media: handle, overlay: { setCues() {}, setSettings() {}, setVisible() {}, clear() {}, dispose() {} },
    parseTimedText: forbidden }, projection.generation);
  return { controller, projection, handle, released };
}

test("Music canonical file uses original locators and the existing managed-source lifecycle, never picker/provider", async () => {
  const seen = [], original = seed("audio"), owned = source("audio");
  const { controller, projection, fixture } = await music(async request => { seen.push(request); return owned; });
  try {
    await controller.openCanonicalFile(original);
    await controller.openCanonicalFile(original);
    assert.deepEqual(seen, [original]);
    assert.equal(Object.isFrozen(seen[0]), true);
    assert.equal(fixture.picker.selectCalls.length, 0);
    assert.equal(fixture.mediaHandles[0].loadCalls.length, 1);
    assert.equal(controller.getSnapshot().queue[0].sourceKind, "canonical_file");
    assert.equal(controller.getSnapshot().queue[0].title, owned.displayName);
    assert.equal(controller.getSnapshot().queue[0].providerId, null);
    assert.equal(controller.getSnapshot().queue[0].providerRef, null);
    assert.equal(controller.getSnapshot().queue[0].canonicalFileSeed.cursor, original.cursor);
    assert.equal(fixture.mediaHandles[0].playCallCount, 1);
  } finally { projection.release(); await controller.stop(); }
  assert.deepEqual(fixture.mediaSources.releasedSourceIds, [owned.sourceId]);
});

test("Music canonical source with no normalized display title releases its source without queue insertion or playback", async () => {
  const owned = { ...source("audio"), displayName: " \t\r\n " };
  const { controller, projection, fixture } = await music(async () => owned);
  try {
    await assert.rejects(controller.openCanonicalFile(seed("audio")), error => error instanceof Error && error.message === "file.selection_invalid");
    assert.equal(controller.getSnapshot().queue.length, 0);
    assert.equal(controller.getSnapshot().busy, false);
    assert.equal(fixture.mediaHandles[0].loadCalls.length, 0);
    assert.equal(fixture.mediaHandles[0].playCallCount, 0);
  } finally { projection.release(); await controller.stop(); }
  assert.deepEqual(fixture.mediaSources.releasedSourceIds, [owned.sourceId]);
});

test("unknown Music completion does not auto retry and explicit recovery retains the original call and cursor", async () => {
  const seen = [], original = seed("audio");
  const { controller, projection } = await music(async request => {
    seen.push(request);
    if (seen.length === 1) throw "remote.mutation_effect_uncertain";
    return source("audio");
  });
  try {
    await assert.rejects(controller.openCanonicalFile(original), error => error === "remote.mutation_effect_uncertain");
    await Promise.resolve();
    assert.equal(seen.length, 1);
    await controller.openCanonicalFile(original);
    assert.deepEqual(seen, [original, original]);
  } finally { projection.release(); await controller.stop(); }
});

test("closing Music display keeps accepted canonical work but releases a late source without playback", async () => {
  const ready = deferred(), admitted = deferred(), owned = { ...source("audio"), displayName: " \t\r\n " };
  const { controller, projection, fixture } = await music(async () => { admitted.resolve(); return ready.promise; });
  const pending = controller.openCanonicalFile(seed("audio"));
  await admitted.promise;
  projection.release();
  ready.resolve(owned);
  await assert.rejects(pending, /projection_suspended/);
  assert.equal(fixture.mediaHandles[0].loadCalls.length, 0);
  assert.equal(fixture.mediaHandles[0].playCallCount, 0);
  await controller.stop();
  assert.deepEqual(fixture.mediaSources.releasedSourceIds, [owned.sourceId]);
});

test("Music display closing during managed media load fences late autoplay and releases that same source", async () => {
  const loading = deferred(), admitted = deferred(), owned = source("audio"), handle = new FakeMediaHandle();
  const load = handle.load.bind(handle);
  handle.load = async value => { admitted.resolve(); await loading.promise; await load(value); };
  const fixture = createFakePorts(undefined, () => handle);
  const controller = new MusicPlayerController(new FakeMusicRuntime(), { ...fixture.ports, openMediaSource: forbidden,
    openCanonicalFile: async () => owned });
  const projection = controller.acquireProjectionLease();
  await controller.start();
  const pending = controller.openCanonicalFile(seed("audio"));
  await admitted.promise;
  projection.release();
  loading.resolve();
  await assert.rejects(pending, /projection_suspended/);
  assert.equal(handle.playCallCount, 0);
  await controller.stop();
  assert.deepEqual(fixture.mediaSources.releasedSourceIds, [owned.sourceId]);
});

test("Video canonical file shares the managed loader and release owner without another canonical request after completion", async () => {
  const seen = [], original = seed("video"), owned = source("video");
  const { controller, projection, handle, released } = await video(async request => { seen.push(request); return owned; });
  try {
    assert.equal(await controller.openCanonicalFile(original), true);
    assert.equal(await controller.openCanonicalFile(original), true);
    assert.deepEqual(seen, [original]);
    assert.equal(handle.loadCalls.length, 1);
    assert.equal(handle.playCallCount, 1);
    assert.equal(controller.getSnapshot().title, owned.displayName);
  } finally { projection.release(); await controller.stop(); }
  assert.deepEqual(released, [owned.sourceId]);
});

test("closing Video display never loads or plays a late canonical source on a replacement surface", async () => {
  const ready = deferred(), admitted = deferred(), owned = source("video");
  const { controller, projection, handle, released } = await video(async () => { admitted.resolve(); return ready.promise; });
  const pending = controller.openCanonicalFile(seed("video"));
  await admitted.promise;
  projection.release();
  ready.resolve(owned);
  assert.equal(await pending, false);
  assert.equal(handle.loadCalls.length, 0);
  assert.equal(handle.playCallCount, 0);
  await controller.stop();
  assert.deepEqual(released, [owned.sourceId]);
});

test("Video closing during receipt-scoped annotation loading also fences late autoplay", async () => {
  const loaded = deferred(), admitted = deferred(), owned = source("video");
  const annotations = { forObject: () => annotations,
    list: async () => { admitted.resolve(); await loaded.promise; return { records: [], next_cursor: null }; },
    upsert: forbidden, deleteRecord: forbidden };
  const { controller, projection, handle, released } = await video(async () => owned, annotations);
  const pending = controller.openCanonicalFile(seed("video"));
  await admitted.promise;
  projection.release();
  loaded.resolve();
  assert.equal(await pending, false);
  assert.equal(handle.playCallCount, 0);
  await controller.stop();
  assert.deepEqual(released, [owned.sourceId]);
});

test("missing canonical capability rejects without fallback, and stale/permission failures cannot offer original-call retry", async () => {
  assert.equal(musicCanonicalFileOpenFailure, canonicalFileOpenFailure);
  assert.equal(videoCanonicalFileOpenFailure, canonicalFileOpenFailure);
  for (const [create, kind] of [[music, "audio"], [video, "video"]]) {
    const { controller, projection } = await create();
    try { await assert.rejects(controller.openCanonicalFile(seed(kind)), /media_source.reference_invalid/); }
    finally { projection.release(); await controller.stop(); }
  }
  for (const code of ["local_files.conflict", "local_files.stale_reference", "transfer.denied", "transfer.revoked", "transfer.integrity",
    "transfer.conflict", "transfer.invalid_request", "component.port_retired", "remote.request_context_changed"])
    assert.equal(canonicalFileOpenFailure(code).retryable, false);
  assert.equal(canonicalFileOpenFailure("remote.mutation_effect_uncertain").retryable, true);
  assert.equal(canonicalFileOpenFailure(new Error("transfer.paused")).retryable, true);
});
