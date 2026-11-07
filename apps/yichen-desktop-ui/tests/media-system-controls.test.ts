import assert from "node:assert/strict";
import test from "node:test";
import { createMediaSessionController, type SystemMediaModule } from "../src/tools/media-player/media-session-controller.js";
import { createPictureInPicturePort } from "../src/tools/media-player/picture-in-picture.js";

test("one OS owner follows explicit transport only, does not pause peers and routes system actions without claiming again", async () => {
  const instances = Array.from({ length: 5 }, (_, index) => ({ id: `i${index}`, current: { title: `Track ${index}`, cover: "https://remote.invalid/token" },
    loading: false, desiredPlaying: true, media: { status: "playing", duration: 120, currentTime: 3, rate: 1 } }));
  const subscribers = new Set<() => void>(), controls = new Set<(id: string) => void>();
  const calls: string[] = [], handlers = new Map<MediaSessionAction, MediaSessionActionHandler | null>();
  const publish = () => subscribers.forEach(listener => listener());
  const module: SystemMediaModule = { snapshot: () => ({ instances }), subscribe(listener) { subscribers.add(listener); return () => { subscribers.delete(listener); }; },
    subscribeTransport(listener) { controls.add(listener); return () => { controls.delete(listener); }; },
    async togglePlay(id) { controls.forEach(listener => listener(id)); calls.push(`toggle:${id}`); const item = instances.find(item => item.id === id)!;
      item.desiredPlaying = !item.desiredPlaying;
      item.media.status = item.desiredPlaying ? "playing" : "paused"; publish(); },
    seek(id, seconds) { controls.forEach(listener => listener(id)); calls.push(`seek:${id}`); instances.find(item => item.id === id)!.media.currentTime = seconds; publish(); },
    async next(id) { controls.forEach(listener => listener(id)); calls.push(`next:${id}`); publish(); },
    async previous(id) { controls.forEach(listener => listener(id)); calls.push(`previous:${id}`); publish(); } };
  let position: MediaPositionState | undefined;
  const session = { metadata: null, playbackState: "none", setActionHandler(action: MediaSessionAction, handler: MediaSessionActionHandler | null) { handlers.set(action, handler); },
    setPositionState(value?: MediaPositionState) { position = value; } } as MediaSession;
  const controller = createMediaSessionController({ module, session, createMetadata: data => data as MediaMetadata });
  try {
    publish(); assert.equal(controller.snapshot().ownerId, null, "rendering and existing playback do not seize system ownership");
    module.seek("i1", 8); assert.equal(controller.snapshot().ownerId, "i1");
    assert.deepEqual(session.metadata?.artwork, [], "uncontrolled covers never reach the OS");
    publish(); assert.equal(controller.snapshot().ownerId, "i1");
    module.seek("i3", 12); assert.equal(controller.snapshot().ownerId, "i3");
    assert.ok(instances.every(instance => instance.media.status === "playing"));
    handlers.get("pause")!({ action: "pause" }); await Promise.resolve();
    assert.equal(instances[3]!.media.status, "paused"); assert.equal(controller.snapshot().ownerId, "i3");
    assert.ok(instances.filter(instance => instance.id !== "i3").every(instance => instance.media.status === "playing"));
    handlers.get("play")!({ action: "play" });
    instances[3]!.media.status = "ready";
    const beforeDuplicate = calls.length;
    handlers.get("play")!({ action: "play" });
    assert.equal(calls.length, beforeDuplicate, "a duplicate system Play cannot toggle a still-pending play intent off");
    instances[3]!.media.status = "playing";
    handlers.get("seekto")!({ action: "seekto", seekTime: 200 });
    assert.equal(controller.snapshot().ownerId, "i3"); assert.equal(position?.position, 120);
    instances[3]!.current = null as never; publish(); assert.equal(controller.snapshot().ownerId, "i1");
    instances.forEach(instance => { instance.current = null as never; }); publish();
    assert.equal(controller.snapshot().ownerId, null); assert.equal(session.metadata, null); assert.equal(position, undefined);
  } finally { controller.dispose(); }
  assert.ok([...handlers.values()].every(handler => handler === null));
  assert.equal(subscribers.size, 0); assert.equal(controls.size, 0);
});

test("identity teardown prevents old handlers from writing or controlling a new owner", () => {
  let live = true, toggles = 0;
  let changed: () => void = () => undefined;
  let claim: (id: string) => void = () => undefined;
  const handlers = new Map<MediaSessionAction, MediaSessionActionHandler | null>();
  const module: SystemMediaModule = { snapshot: () => ({ instances: [{ id: "i1", current: { title: "Owner" }, loading: false,
    media: { status: "playing", duration: 120, currentTime: 0, rate: 1 } }] }),
    subscribe: listener => { changed = listener; return () => undefined; },
    subscribeTransport: listener => { claim = listener; return () => undefined; },
    togglePlay: async () => { toggles++; }, seek() {}, next: async () => undefined, previous: async () => undefined };
  const session = { metadata: null, playbackState: "none", setActionHandler(action: MediaSessionAction, handler: MediaSessionActionHandler | null) { handlers.set(action, handler); }, setPositionState() {} } as unknown as MediaSession;
  const controller = createMediaSessionController({ module, session, isCurrent: () => live });
  claim("i1"); changed();
  const oldHandler = handlers.get("play")!; live = false; controller.dispose(); oldHandler({ action: "play" });
  assert.equal(toggles, 0); assert.equal(session.metadata, null);
});

test("PiP always requests its original video, isolates another instance's events and never pauses on leaving", async () => {
  const listeners = new Map<string, () => void>();
  let exits = 0, requests = 0;
  const doc = { pictureInPictureEnabled: true, pictureInPictureElement: null as unknown,
    async exitPictureInPicture() { exits++; doc.pictureInPictureElement = null; listeners.get("leavepictureinpicture")?.(); } };
  const video = { ownerDocument: doc, readyState: 4, videoWidth: 640, videoHeight: 360,
    async requestPictureInPicture() { requests++; doc.pictureInPictureElement = video; listeners.get("enterpictureinpicture")?.(); return {} as PictureInPictureWindow; },
    addEventListener(name: string, listener: () => void) { listeners.set(name, listener); }, removeEventListener(name: string) { listeners.delete(name); } };
  const presentation = createPictureInPicturePort(video as unknown as HTMLVideoElement);
  assert.equal(presentation.port.snapshot().eligible, true); await presentation.port.request();
  assert.equal(requests, 1); assert.equal(presentation.port.snapshot().active, true);
  doc.pictureInPictureElement = {}; listeners.get("leavepictureinpicture")?.();
  assert.equal(presentation.port.snapshot().active, false); await presentation.port.exit(); assert.equal(exits, 0);
  await presentation.port.request(); await presentation.port.exit(); assert.equal(exits, 1);
  presentation.dispose(); assert.equal(listeners.size, 0);
});
