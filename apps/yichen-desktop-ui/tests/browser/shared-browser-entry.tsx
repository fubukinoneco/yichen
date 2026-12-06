import { createRoot } from "react-dom/client";
import type { DisplayMode, MediaPort, PlaylistEntry } from "../../src/modules/multimedia/contracts.js";
import { MultimediaSurface } from "../../src/modules/multimedia/multimedia-surface.js";
import { createMultimediaRuntime } from "../../src/modules/multimedia/runtime.js";
import { ResourceUseAcceptanceUnknownError } from "../../src/platform/resource-use.js";
import { createMediaSessionController } from "../../src/tools/media-player/media-session-controller.js";
import { createPersistentMediaPlayer } from "../../src/tools/media-player/persistent-media-player.js";

const players = new Map<string, { element: HTMLVideoElement; loads: string[] }>();
const assets = new Map<string, { bytes: Uint8Array; mimeType: string }>();
const leases = new Set<number>();
let sequence = 0, live = true;
const resolveGates = new Map<string, { promise: Promise<void>; release: () => void }>();
const errors = new Map<string, "reject" | "unknown">();
const handlers = new Map<MediaSessionAction, MediaSessionActionHandler | null>();
const session = navigator.mediaSession;
const sessionProxy = {
  get metadata() { return session.metadata; }, set metadata(value: MediaMetadata | null) { session.metadata = value; },
  get playbackState() { return session.playbackState; }, set playbackState(value: MediaSessionPlaybackState) { session.playbackState = value; },
  setActionHandler(action: MediaSessionAction, handler: MediaSessionActionHandler | null) { handlers.set(action, handler); session.setActionHandler(action, handler); },
  setPositionState(state?: MediaPositionState) { session.setPositionState(state); },
} as MediaSession;
const entry = (name: string): PlaylistEntry => ({ id: name, ref: { kind: "local", resourceId: "1", itemId: name }, title: name, availability: "unchecked" });
const runtime = createMultimediaRuntime({
  persistence: { load: async () => [], save: async () => undefined },
  createMedia(id): MediaPort {
    const element = document.createElement("video"), port = createPersistentMediaPlayer({ element, document, loadTimeoutMs: 2000 });
    element.muted = true;
    const record = { element, loads: [] as string[] }; players.set(id, record);
    return { ...port, presentation: port.presentation,
      load(source, options) { record.loads.push(source.displayName ?? ""); return port.load(source, options); },
      play: () => port.play(), pause: () => port.pause(), seek: time => port.seek(time), setVolume: value => port.setVolume(value),
      setMuted: value => port.setMuted(value), setRate: value => port.setRate(value), snapshot: () => port.snapshot(), subscribe: listener => port.subscribe(listener),
      attach: (target, visible) => port.attach(target, visible), dispose() { port.dispose(); players.delete(id); } };
  },
  resources: { async resolve(ref, signal) {
    if (ref.kind !== "local") return { status: "invalid", message: "fixture_reference_missing" };
    await resolveGates.get(ref.itemId)?.promise;
    signal.throwIfAborted();
    if (ref.itemId === "offline") return { status: "unavailable", message: "fixture_provider_offline" };
    const asset = assets.get(ref.itemId);
    if (!asset) return { status: "invalid", message: "fixture_not_indexed" };
    const lease = ++sequence; leases.add(lease);
    return { status: "available", resource: { ref, title: `实际解码素材 ${ref.itemId}`, subtitle: "隔离资料投影", revision: `source-${lease}`, mimeType: asset.mimeType },
      source: { kind: "bytes", bytes: asset.bytes, displayName: ref.itemId, mimeType: asset.mimeType },
      accept: () => {
        if (errors.get(ref.itemId) === "unknown") throw new ResourceUseAcceptanceUnknownError(`use-${lease}`, new Error("fixture_lost_ack"));
        if (errors.get(ref.itemId) === "reject") throw new Error("fixture_accept_rejected");
      }, release: () => { leases.delete(lease); } };
  } },
  details: {
    async load(resource, signal) {
      signal.throwIfAborted();
      return { ref: resource.ref, sourceRevision: resource.revision, metadataRevision: "fixture-credential-7", source: "隔离测试的正式字段投影", updatedAt: 1234,
        canReveal: false, commentsError: null, fields: [{ key: "creator", stage: "stage1", values: ["测试素材作者"], provenance: ["显式隔离测试资料"] }],
        comments: [{ id: "reference", kind: "reference", title: "引用材料完整标题", text: "这是明确标记的隔离测试评论材料，不是平台观众记录。\n文本保留真实换行与来源字段。", source: "https://fixture.invalid/reference", provenance: ["只读源字段"] },
          { id: "manual", kind: "manual", title: "人工评论", text: "隔离测试中的人工评论全文，不拆造作者、时间或点赞。", source: null, provenance: [] }] };
    }, async reveal() { throw new Error("fixture_has_no_native_location"); },
  },
});
const system = createMediaSessionController({ module: runtime.module, session: sessionProxy, isCurrent: () => live });
const root = createRoot(document.getElementById("root")!);
const initialId = runtime.module.snapshot().activeInstanceId;
const render = (mode: DisplayMode = "page") => root.render(<MultimediaSurface runtime={runtime} instanceId={initialId} displayMode={mode} showModuleRail={false} />);
const api = {
  runtime, system, players, handlers, initialId, render,
  play: (name: string, id = initialId) => runtime.module.playResourceQueue(id, { entries: [entry(name)], context: { kind: "resource", id: name, name } }),
  defer(name: string) { let release!: () => void; const promise = new Promise<void>(done => { release = done; }); resolveGates.set(name, { promise, release }); },
  release(name: string) { resolveGates.get(name)?.release(); resolveGates.delete(name); },
  error(name: string, error: "reject" | "unknown" | null) { if (error === null) errors.delete(name); else errors.set(name, error); },
  metrics: () => ({ leases: leases.size, players: [...players].map(([id, record]) => ({ id, loads: record.loads, time: record.element.currentTime, paused: record.element.paused,
    source: runtime.module.snapshot().instances.find(instance => instance.id === id)?.current?.revision })) }),
  async dispose() { live = false; system.dispose(); root.unmount(); await runtime.dispose(); return { leases: leases.size, players: players.size }; },
  ready: Promise.resolve(),
};
api.ready = Promise.all(["audio.wav", "landscape.mp4"].map(async name => {
  const bytes = new Uint8Array(await (await fetch(`/assets/${name}`)).arrayBuffer());
  const mimeType = name.endsWith("wav") ? "audio/wav" : "video/mp4";
  for (const key of name.endsWith("wav") ? ["a", "b", "c"] : ["video"]) assets.set(key, { bytes, mimeType });
})).then(async () => { assets.set("bad", { bytes: Uint8Array.of(0, 1, 2, 3), mimeType: "audio/wav" }); await runtime.module.ready; render(); });
Object.assign(window, { sharedMediaVerification: api });
