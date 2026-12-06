import test from "node:test";
import assert from "node:assert/strict";
import { resourceKey, type MediaPort, type MediaSnapshot, type MediaSource, type ModuleSnapshot } from "../src/modules/multimedia/contracts.js";
import { createPresentationTools } from "../src/modules/multimedia/adapters/presentation-tools.js";
import { parseTimedText } from "../src/tools/timed-text/timed-text.js";
import { createMultimediaMediaPort } from "../src/tools/media-player/persistent-media-player.js";
import { createMultimediaOverlay } from "../src/tools/video-tool/timed-text-presentation.js";
import { createTimedTrackTimeline } from "../src/tools/timed-text/timed-track-timeline.js";

class FakeNode extends EventTarget {
  readonly tagName: string;
  parentNode: FakeNode | null = null;
  children: FakeNode[] = [];
  hidden = false;
  style: Record<string, string> = {};
  attributes = new Map<string, string>();
  constructor(tagName = "DIV") { super(); this.tagName = tagName; }
  appendChild<T extends FakeNode>(node: T): T {
    node.remove(); node.parentNode = this; this.children.push(node); return node;
  }
  remove(): void {
    if (this.parentNode === null) return;
    this.parentNode.children = this.parentNode.children.filter((child) => child !== this);
    this.parentNode = null;
  }
  setAttribute(key: string, value: string): void { this.attributes.set(key, value); }
  removeAttribute(key: string): void { this.attributes.delete(key); }
}

class FakeVideo extends FakeNode {
  src = "";
  currentTime = 0;
  duration = 120;
  volume = 1;
  muted = false;
  ended = false;
  error: { code: number } | null = null;
  videoWidth = 0;
  videoHeight = 0;
  defaultPlaybackRate = 1;
  preservesPitch = false;
  rateTransform = (rate: number): number => rate;
  private appliedRate = 1;
  loadCalls = 0;
  pauseCalls = 0;
  playFailure: Error | null = null;
  playPromise: Promise<void> | null = null;
  readonly registered = new Map<string, Set<EventListenerOrEventListenerObject>>();
  constructor() { super("VIDEO"); }
  get playbackRate(): number { return this.appliedRate; }
  set playbackRate(rate: number) { this.appliedRate = this.rateTransform(rate); }
  override addEventListener(type: string, callback: EventListenerOrEventListenerObject | null, options?: boolean | AddEventListenerOptions): void {
    super.addEventListener(type, callback, options);
    if (callback === null) return;
    const listeners = this.registered.get(type) ?? new Set();
    listeners.add(callback); this.registered.set(type, listeners);
  }
  override removeEventListener(type: string, callback: EventListenerOrEventListenerObject | null, options?: boolean | EventListenerOptions): void {
    super.removeEventListener(type, callback, options);
    if (callback !== null) this.registered.get(type)?.delete(callback);
  }
  override removeAttribute(key: string): void { super.removeAttribute(key); if (key === "src") this.src = ""; }
  load(): void { this.loadCalls += 1; }
  play(): Promise<void> { return this.playPromise ?? (this.playFailure === null ? Promise.resolve() : Promise.reject(this.playFailure)); }
  pause(): void { this.pauseCalls += 1; this.dispatchEvent(new Event("pause")); }
  metadata(width: number, height: number): void { this.videoWidth = width; this.videoHeight = height; this.dispatchEvent(new Event("loadedmetadata")); }
  get listenerCount(): number { return [...this.registered.values()].reduce((count, listeners) => count + listeners.size, 0); }
}

class FakeCanvas extends FakeNode {
  width = 960;
  height = 540;
  paints: Array<{ text: string; x: number; y: number }> = [];
  clears = 0;
  context = {
    clearRect: () => { this.clears += 1; this.paints = []; },
    measureText: (text: string) => ({ width: text.length * 8 }),
    fillText: (text: string, x: number, y: number) => { this.paints.push({ text, x, y }); },
    globalAlpha: 1, font: "", fillStyle: "", shadowColor: "", shadowBlur: 0,
  };
  constructor() { super("CANVAS"); }
  getContext(): typeof this.context { return this.context; }
  getBoundingClientRect(): { width: number; height: number } { return { width: 960, height: 540 }; }
}

function source(id = "test", mimeType = "video/mp4"): MediaSource {
  return { kind: "reference", sourceId: id, url: `http://yichen-media.localhost/${id}`, displayName: "Preview", mimeType, sizeBytes: 128 };
}
function player(): { video: FakeVideo; parking: FakeNode; port: MediaPort } {
  const video = new FakeVideo(), parking = new FakeNode();
  return { video, parking, port: createMultimediaMediaPort({ element: video as unknown as HTMLVideoElement, parking: parking as unknown as HTMLElement }) };
}
async function ready(port: MediaPort, video: FakeVideo, mime = "video/mp4", width = 1920, height = 1080): Promise<void> {
  const loading = port.load(source("test", mime)); video.metadata(width, height); await loading;
}
const bytes = (text: string): Uint8Array => new TextEncoder().encode(text);
const SRT = bytes("1\n00:00:01,000 --> 00:00:03,000\nSubtitle\n");
const XML = bytes('<i><d p="1,1,25,16777215,0,0,user,1">Moving text</d></i>');
const LRC = bytes("[00:00.00]First\n[00:02.00]Second\n");

function presentationHarness() {
  let held = false, rejectedWrites = 0;
  const document = { createElement(tag: string) { assert.equal(tag, "canvas"); return new FakeCanvas(); } } as unknown as Document;
  const presentation = createPresentationTools({ mediaOptions: { document }, createMedia: () => player().port,
    isWriteBlocked: () => held, onWriteBlocked: () => { rejectedWrites += 1; } });
  const first = presentation.create("one"), second = presentation.create("two");
  const ref = { kind: "local" as const, resourceId: "folder", itemId: "media" };
  const reconcile = (revision: string) => presentation.reconcile({ instances: [
    { id: "one", current: { ref, revision } }, { id: "two", current: { ref, revision } },
  ] } as ModuleSnapshot);
  reconcile("r1");
  return { presentation, reconcile, key: `${resourceKey(ref)}:r1`, setHeld(value: boolean) { held = value; },
    rejectedWrites: () => rejectedWrites, dispose() { first.dispose(); second.dispose(); } };
}

test("provided tracks keep stable independent IDs, validate replacement and stay with their resource owner", () => {
  const h = presentationHarness();
  const document = parseTimedText({ bytes: LRC, source_name: "Original.lrc", format: "lrc" });
  try {
    h.presentation.importProvidedTrack("one", "provider-original", "Original", "lyric", document, h.key);
    h.presentation.importProvidedTrack("one", "provider-translated", "Translation", "lyric", document, h.key);
    h.presentation.importProvidedTrack("one", "provider-original", "Updated original", "lyric",
      { ...document, cues: document.cues.slice(0, 1) }, h.key);
    assert.deepEqual(h.presentation.snapshot().tracks.one?.map(track => [track.id, track.name, track.cueCount]), [
      ["provider-original", "Updated original", 1], ["provider-translated", "Translation", 2],
    ]);
    assert.equal(h.presentation.snapshot().tracks.two?.length, 0);
    const accepted = h.presentation.snapshot();
    assert.throws(() => h.presentation.importProvidedTrack("one", "provider-original", "Late", "lyric", document, "stale:r0"));
    assert.throws(() => h.presentation.importProvidedTrack("one", "provider-original", "Wrong format", "danmaku", document, h.key));
    assert.throws(() => h.presentation.importProvidedTrack("one", "invalid/id", "Bad ID", "lyric", document, h.key));
    assert.throws(() => h.presentation.importProvidedTrack("one", "provider-original", " ", "lyric", document, h.key));
    assert.equal(h.presentation.snapshot(), accepted, "invalid replacements must preserve the accepted tracks");
    h.setHeld(true);
    assert.equal(h.presentation.importProvidedTrack("one", "provider-original", "Late metadata", "lyric", document, h.key), false);
    assert.equal(h.presentation.importTrackBytes("one", LRC, "Late.lrc", "lyric", h.key), false);
    assert.equal(h.presentation.snapshot(), accepted, "display-only rejection cannot invalidate an accepted source or its tracks");
    assert.equal(h.rejectedWrites(), 2);
    h.setHeld(false);
    assert.equal(h.presentation.importProvidedTrack("one", "provider-original", "Resumed metadata", "lyric", document, h.key), true);
  } finally { h.dispose(); }
});

test("byte track imports preserve the default ID, support parallel translation and reject late source completions", () => {
  const h = presentationHarness();
  try {
    h.presentation.importTrackBytes("one", LRC, "Original.lrc", "lyric", h.key);
    h.presentation.importTrackBytes("one", LRC, "Translation.lrc", "lyric", h.key, "provider-translated");
    assert.deepEqual(h.presentation.snapshot().tracks.one?.map(track => track.id), ["user-lyric", "provider-translated"]);
    h.reconcile("r2");
    assert.equal(h.presentation.snapshot().tracks.one?.length, 0);
    assert.throws(() => h.presentation.importTrackBytes("one", LRC, "Late.lrc", "lyric", h.key, "provider-translated"));
    assert.equal(h.presentation.snapshot().tracks.one?.length, 0);
    assert.throws(() => h.presentation.importTrackBytes("missing", LRC, "Other.lrc", "lyric", h.key));
  } finally { h.dispose(); }
});

function frameHarness(): { pending: Map<number, FrameRequestCallback>; tick(): void; restore(): void } {
  const previous = { request: globalThis.requestAnimationFrame, cancel: globalThis.cancelAnimationFrame, ratio: globalThis.devicePixelRatio, observer: globalThis.ResizeObserver };
  const pending = new Map<number, FrameRequestCallback>();
  let counter = 0;
  globalThis.requestAnimationFrame = (callback) => { const id = ++counter; pending.set(id, callback); return id; };
  globalThis.cancelAnimationFrame = (id) => { pending.delete(id); };
  Object.defineProperty(globalThis, "devicePixelRatio", { configurable: true, value: 1 });
  globalThis.ResizeObserver = undefined as unknown as typeof ResizeObserver;
  return {
    pending,
    tick(): void {
      const next = pending.entries().next();
      if (next.done) throw new Error("No animation frame is pending.");
      const [id, callback] = next.value;
      pending.delete(id); callback(0);
    },
    restore(): void {
      globalThis.requestAnimationFrame = previous.request; globalThis.cancelAnimationFrame = previous.cancel;
      Object.defineProperty(globalThis, "devicePixelRatio", { configurable: true, value: previous.ratio });
      globalThis.ResizeObserver = previous.observer;
    },
  };
}

test("one persistent video reparents and parks without reload, pause, or MIME-based picture guesses", async () => {
  const { video, parking, port } = player();
  const first = new FakeNode(), second = new FakeNode();
  assert.equal(port.snapshot().picture, "unknown");
  assert.equal(video.parentNode, parking);
  await ready(port, video, "audio/mp4", 1280, 720);
  assert.equal(port.snapshot().picture, "present");
  assert.equal(port.snapshot().width, 1280);
  await port.play();
  const loads = video.loadCalls, pauses = video.pauseCalls;
  port.attach(first as unknown as HTMLElement, true);
  port.attach(second as unknown as HTMLElement, false);
  assert.equal(video.parentNode, second);
  assert.equal(video.style.display, "none");
  assert.equal(port.snapshot().status, "playing");
  port.attach(null, false);
  assert.equal(video.parentNode, parking);
  assert.equal(video.loadCalls, loads);
  assert.equal(video.pauseCalls, pauses);
  const reloading = port.load(source("audio-only", "video/mp4"));
  assert.equal(port.snapshot().picture, "unknown");
  video.metadata(0, 0); await reloading;
  assert.equal(port.snapshot().picture, "absent");
  port.dispose();
  assert.equal(video.listenerCount, 0);
  assert.equal(video.parentNode, null);
  assert.equal(parking.children.length, 0);
});

test("rate bounds use the actual applied browser value and live snapshots read the playback clock", async () => {
  const { video, port } = player();
  await ready(port, video);
  assert.equal(video.preservesPitch, true);
  video.rateTransform = (rate) => Math.round(rate * 2) / 2;
  port.setRate(1.26);
  assert.equal(port.snapshot().rate, 1.5);
  assert.equal(video.defaultPlaybackRate, 1.5);
  assert.throws(() => port.setRate(Number.NaN), { code: "invalid_rate" });
  assert.throws(() => port.setRate(0.49), { code: "invalid_rate" });
  assert.throws(() => port.setRate(2.01), { code: "invalid_rate" });
  video.currentTime = 17.125;
  assert.equal(port.snapshot().currentTime, 17.125);
  await ready(port, video);
  assert.equal(port.snapshot().rate, 1.5);
  port.dispose();
});

test("playing or pausing a pending source cannot falsely report that its metadata has no picture", async () => {
  const { video, port } = player();
  const loading = port.load(source("not-yet-known"));
  port.pause();
  assert.equal(port.snapshot().picture, "unknown");
  await port.play();
  assert.equal(port.snapshot().picture, "unknown");
  video.metadata(320, 240); await loading;
  assert.equal(port.snapshot().picture, "present");
  port.dispose();
});

test("replacement, late callbacks, and pending disposal retain the existing generation guards", async () => {
  const { video, port } = player();
  const original = port.load(source("old"));
  const rejectedOriginal = assert.rejects(original, { code: "load_replaced" });
  const oldMetadata = [...(video.registered.get("loadedmetadata") ?? [])];
  const newer = port.load(source("new"));
  for (const listener of oldMetadata) if (typeof listener === "function") listener.call(video, new Event("loadedmetadata"));
  assert.equal(port.snapshot().status, "loading");
  assert.equal(port.snapshot().picture, "unknown");
  video.metadata(640, 480); await newer; await rejectedOriginal;
  const pending = port.load(source("pending"));
  const rejectedPending = assert.rejects(pending, { code: "disposed" });
  let disposalEvents = 0;
  port.subscribe((snapshot) => { if (snapshot.status === "disposed") disposalEvents += 1; });
  port.subscribe(() => { throw new Error("observer failure"); });
  port.dispose(); port.dispose(); await rejectedPending;
  assert.equal(disposalEvents, 1);
  assert.equal(video.listenerCount, 0);
  assert.throws(() => port.attach(null, false), { code: "disposed" });
});

test("play failures expose bounded safe errors rather than browser causes or source locations", async () => {
  const { video, port } = player();
  await ready(port, video);
  video.playFailure = new Error("secret-token https://private.example/file?password=secret");
  await assert.rejects(port.play(), (error: unknown) => {
    assert.equal((error as { code: string }).code, "play_rejected");
    assert.doesNotMatch(String(error), /secret|private\.example/u);
    assert.equal(Object.hasOwn(error as object, "cause"), false);
    return true;
  });
  assert.doesNotMatch(port.snapshot().error ?? "", /secret|private\.example/u);
  port.dispose();
});

test("timeline uses existing parsers and lyric synchronization with independently shifted tracks", () => {
  const timeline = createTimedTrackTimeline();
  timeline.parseTrack({ id: "sub", kind: "subtitle", bytes: SRT, sourceName: "captions.srt", offsetMs: 500 });
  timeline.parseTrack({ id: "lyric", kind: "lyric", bytes: LRC, sourceName: "song.lrc", offsetMs: -500 });
  timeline.parseTrack({ id: "dan", kind: "danmaku", bytes: XML, sourceName: "comments.xml" });
  assert.equal(timeline.at(1200).subtitles.length, 0);
  assert.equal(timeline.at(1500).subtitles[0]?.cue.text, "Subtitle");
  assert.equal(timeline.at(1600).lyrics[0]?.cue.text, "Second");
  assert.equal(timeline.at(1500).danmaku[0]?.cue.text, "Moving text");
  timeline.setEnabled("dan", false);
  assert.equal(timeline.at(1500).danmaku.length, 0);
  timeline.setOffset("sub", -500);
  assert.equal(timeline.at(500).subtitles.length, 1);
  assert.throws(() => timeline.setOffset("sub", Number.NaN), /invalid_timed_text_offset/u);
  assert.throws(() => timeline.parseTrack({ id: "wrong", kind: "lyric", bytes: XML, sourceName: "comments.xml" }), /format_mismatch/u);
  timeline.dispose();
  assert.throws(() => timeline.at(1), /timeline_disposed/u);
});

test("null-ended lyric cues are bounded to the next distinct line instead of accumulating", () => {
  const timeline = createTimedTrackTimeline();
  timeline.setTrack({ id: "null-lyrics", kind: "lyric", offsetMs: 100, document: {
    format: "lrc", metadata: {}, cues: [
      { id: "first", start_ms: 0, end_ms: null, text: "First" },
      { id: "translation", start_ms: 0, end_ms: null, text: "Translation" },
      { id: "second", start_ms: 2000, end_ms: null, text: "Second" },
    ],
  } });
  const cues = timeline.presentationCues();
  assert.equal(cues[0]?.end_ms, 2100);
  assert.equal(cues[1]?.end_ms, 2100);
  assert.deepEqual(cues.filter((cue) => cue.start_ms <= 2500 && (cue.end_ms === null || cue.end_ms > 2500)).map((cue) => cue.text), ["Second"]);
  timeline.dispose();
});

test("presentation cue kind selection is a read-only optional projection and preserves the old default", () => {
  const timeline = createTimedTrackTimeline();
  try {
    timeline.parseTrack({ id: "lyric", kind: "lyric", bytes: LRC, sourceName: "lines.lrc" });
    timeline.parseTrack({ id: "subtitle", kind: "subtitle", bytes: SRT, sourceName: "subtitles.srt" });
    timeline.parseTrack({ id: "danmaku", kind: "danmaku", bytes: XML, sourceName: "comments.xml" });
    const before = timeline.snapshot();
    const all = timeline.presentationCues();
    assert.equal(all.length, 4);
    assert.deepEqual(timeline.presentationCues(["subtitle", "danmaku"]).map(cue => cue.text), ["Subtitle", "Moving text"]);
    assert.deepEqual(timeline.presentationCues([]), []);
    assert.deepEqual(timeline.presentationCues(), all);
    assert.deepEqual(timeline.snapshot(), before);
    assert.deepEqual(timeline.at(1500).lyrics.map(item => item.cue.text), ["First"]);
  } finally { timeline.dispose(); }
});

test("lyric frames stay on the matching instance and revision and use the existing timeline offsets", () => {
  const h = presentationHarness();
  try {
    h.presentation.importTrackBytes("one", LRC, "Original.lrc", "lyric", h.key);
    assert.equal(h.presentation.snapshot().lyrics.one?.resource, h.key);
    assert.equal(h.presentation.snapshot().lyrics.one?.tracks.length, 1);
    assert.equal(h.presentation.snapshot().lyrics.two?.tracks.length, 0);
    assert.deepEqual(h.presentation.lyricFrame("one", h.key, 2500).map(item => item.cue.text), ["Second"]);
    assert.deepEqual(h.presentation.lyricFrame("two", h.key, 2500), []);
    assert.deepEqual(h.presentation.lyricFrame("one", "wrong:r0", 2500), []);
    assert.deepEqual(h.presentation.lyricFrame("one", h.key, Number.NaN), []);
    h.presentation.setTrackOffset("one", "user-lyric", 1000);
    assert.deepEqual(h.presentation.lyricFrame("one", h.key, 2500).map(item => item.cue.text), ["First"]);
    h.presentation.setTrackEnabled("one", "user-lyric", false);
    assert.deepEqual(h.presentation.lyricFrame("one", h.key, 2500), []);
    h.reconcile("r2");
    assert.equal(h.presentation.snapshot().lyrics.one?.tracks.length, 0);
    assert.equal(h.presentation.snapshot().lyrics.one?.resource, h.key.replace(/r1$/u, "r2"));
    assert.deepEqual(h.presentation.lyricFrame("one", h.key, 2500), []);
  } finally { h.dispose(); }
});

test("one decoder routes lyrics to scrolling audio presentation or the video canvas, never both", async () => {
  const frames = frameHarness();
  const { video, port } = player();
  const canvas = new FakeCanvas(), target = new FakeNode();
  const document = { createElement: () => canvas } as unknown as Document;
  const presentation = createPresentationTools({ createMedia: () => port, mediaOptions: { document } });
  const media = presentation.create("one");
  try {
    await ready(media, video, "audio/wav", 0, 0);
    const ref = { kind: "local" as const, resourceId: "package", itemId: "audio" };
    presentation.reconcile({ instances: [{ id: "one", current: { ref, revision: "r1" } }] } as ModuleSnapshot);
    const key = presentation.resourceKey("one")!;
    presentation.importTrackBytes("one", LRC, "Original.lrc", "lyric", key);
    media.attach(target as unknown as HTMLElement, true);
    media.seek(1);
    assert.equal(canvas.paints.length, 0, "the audio canvas must not duplicate scrolling lyric text");
    assert.equal(frames.pending.size, 0, "scrolling text uses existing media updates, not another animation clock");
    assert.deepEqual(presentation.lyricFrame("one", key, 1000).map(item => item.cue.text), ["First"]);
    video.metadata(1280, 720);
    assert.ok(canvas.paints.some(item => item.text === "First"), "video presentation retains the original lyric canvas");
    video.metadata(0, 0);
    assert.equal(canvas.paints.length, 0);
    assert.deepEqual(presentation.lyricFrame("one", key, 1000).map(item => item.cue.text), ["First"]);
    assert.equal(video.loadCalls, 1, "picture and presentation changes cannot reload or duplicate the decoder");
  } finally { media.dispose(); frames.restore(); }
});

test("an advance offset preserves elapsed danmaku motion and the existing default lifetime", () => {
  const timeline = createTimedTrackTimeline();
  timeline.setTrack({ id: "advanced", kind: "danmaku", offsetMs: -1000, document: {
    format: "dplayer_json", metadata: {}, cues: [{ id: "scroll", start_ms: 0, end_ms: null, text: "Already moving", mode: "scroll" }],
  } });
  const [cue] = timeline.presentationCues();
  assert.equal(cue?.start_ms, -1000);
  assert.equal(cue?.end_ms, 3000);
  assert.equal(timeline.at(2999).danmaku.length, 1);
  assert.equal(timeline.at(3000).danmaku.length, 0);
  timeline.dispose();
});

test("overlay has no RAF while hidden, empty, detached, or paused and follows the live media clock", async () => {
  const frames = frameHarness();
  const { video, port } = player();
  const timeline = createTimedTrackTimeline(), canvas = new FakeCanvas(), target = new FakeNode();
  try {
    await ready(port, video);
    const overlay = createMultimediaOverlay(port, timeline, { canvas: canvas as unknown as HTMLCanvasElement });
    timeline.setTrack({ id: "dan", kind: "danmaku", document: { format: "dplayer_json", metadata: {}, cues: [{ id: "one", start_ms: 0, end_ms: 4000, text: "Moving", mode: "scroll" }] } });
    assert.equal(frames.pending.size, 0);
    overlay.attach(target as unknown as HTMLElement, true);
    assert.equal(frames.pending.size, 0);
    await port.play();
    assert.equal(frames.pending.size, 1);
    frames.tick();
    const initialX = canvas.paints[0]!.x;
    video.currentTime = 1;
    frames.tick();
    assert.ok(canvas.paints[0]!.x < initialX, "the overlay clock advances without timeupdate");
    overlay.attach(target as unknown as HTMLElement, false);
    assert.equal(frames.pending.size, 0);
    assert.equal(port.snapshot().status, "playing");
    overlay.attach(target as unknown as HTMLElement, true);
    assert.equal(frames.pending.size, 1);
    timeline.clear();
    assert.equal(frames.pending.size, 0);
    timeline.parseTrack({ id: "sub", kind: "subtitle", bytes: SRT, sourceName: "sub.srt" });
    assert.equal(frames.pending.size, 1);
    port.pause();
    assert.equal(frames.pending.size, 0);
    overlay.attach(null, false);
    await port.play();
    assert.equal(frames.pending.size, 0);
    overlay.attach(target as unknown as HTMLElement, true);
    assert.equal(frames.pending.size, 1);
    timeline.dispose();
    assert.equal(frames.pending.size, 0);
    overlay.dispose();
    assert.equal(canvas.parentNode, null);
  } finally { port.dispose(); timeline.dispose(); frames.restore(); }
});

test("media elements cannot be adopted into another document or WebView", () => {
  const document = {} as Document, otherDocument = {} as Document;
  const video = new FakeVideo(), parking = new FakeNode(), target = new FakeNode();
  Object.defineProperty(video, "ownerDocument", { value: document });
  Object.defineProperty(parking, "ownerDocument", { value: document });
  Object.defineProperty(target, "ownerDocument", { value: otherDocument });
  const port = createMultimediaMediaPort({ element: video as unknown as HTMLVideoElement, parking: parking as unknown as HTMLElement });
  assert.throws(() => port.attach(target as unknown as HTMLElement, true), { code: "projection_document_mismatch" });
  assert.equal(video.parentNode, parking);
  assert.equal(video.loadCalls, 0);
  port.dispose();
});

test("danmaku density never drops subtitle or lyric cues", async () => {
  const frames = frameHarness();
  const { video, port } = player();
  const timeline = createTimedTrackTimeline(), canvas = new FakeCanvas(), target = new FakeNode();
  try {
    await ready(port, video);
    timeline.setTrack({ id: "subtitles", kind: "subtitle", document: { format: "srt", metadata: {},
      cues: Array.from({ length: 10 }, (_, index) => ({ id: String(index), start_ms: 0, end_ms: 3000, text: `Subtitle ${index}` })) } });
    assert.ok(timeline.presentationCues().every(cue => cue.mode === "subtitle"));
    const overlay = createMultimediaOverlay(port, timeline, { canvas: canvas as unknown as HTMLCanvasElement,
      settings: { densityPercent: 10, direction: "right_to_left", regionPercent: 25, opacityPercent: 10 } });
    overlay.attach(target as unknown as HTMLElement, true);
    assert.equal(canvas.paints.length, 10);
    assert.equal(frames.pending.size, 0);
    overlay.dispose();
  } finally { port.dispose(); timeline.dispose(); frames.restore(); }
});

test("narrow subtitle canvases use readable fixed-size wrapped lines", async () => {
  const frames = frameHarness();
  const { video, port } = player();
  const timeline = createTimedTrackTimeline(), canvas = new FakeCanvas(), target = new FakeNode();
  canvas.getBoundingClientRect = () => ({ width: 180, height: 160 });
  try {
    await ready(port, video);
    timeline.setTrack({ id: "wrapped", kind: "subtitle", document: { format: "srt", metadata: {}, cues: [{
      id: "long", start_ms: 0, end_ms: 3000, text: "A long caption must wrap within its narrow viewport\nSecond line",
    }] } });
    const overlay = createMultimediaOverlay(port, timeline, { canvas: canvas as unknown as HTMLCanvasElement });
    overlay.attach(target as unknown as HTMLElement, true);
    assert.match(canvas.context.font, /^18px /u);
    assert.ok(canvas.paints.length >= 3);
    assert.ok(canvas.paints.every(line => line.x >= 0 && line.x + line.text.length * 8 <= 180));
    assert.ok(new Set(canvas.paints.map(line => line.y)).size === canvas.paints.length);
    overlay.dispose();
  } finally { port.dispose(); timeline.dispose(); frames.restore(); }
});
