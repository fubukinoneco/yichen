import { createRoot, type Root } from "react-dom/client";
import { createMultimediaRuntime } from "../../src/modules/multimedia/runtime.js";
import { MultimediaSurface } from "../../src/modules/multimedia/multimedia-surface.js";
import type { DisplayMode, MediaPort, PlaylistEntry } from "../../src/modules/multimedia/contracts.js";
import { createPersistentMediaPlayer } from "../../src/tools/media-player/persistent-media-player.js";
import { createMultimediaResourceCatalog } from "../../src/platform/multimedia-resource-catalog.js";
import type { ResourceManagerRuntimePort } from "../../src/platform/resource-manager-runtime.js";

async function portraitBytes(): Promise<Uint8Array> {
  const canvas = document.createElement("canvas");
  canvas.width = 180; canvas.height = 320;
  const context = canvas.getContext("2d")!;
  const stream = canvas.captureStream(12);
  const recorder = new MediaRecorder(stream, { mimeType: "video/webm;codecs=vp8" });
  const chunks: Blob[] = [];
  const completed = new Promise<Blob>((resolve, reject) => {
    recorder.ondataavailable = event => { if (event.data.size) chunks.push(event.data); };
    recorder.onstop = () => resolve(new Blob(chunks, { type: "video/webm" }));
    recorder.onerror = () => reject(new Error("portrait fixture recorder failed"));
  });
  let frame = 0;
  const draw = () => {
    context.fillStyle = frame % 2 ? "#287e98" : "#467d3c";
    context.fillRect(0, 0, 180, 320);
    context.fillStyle = "#e6ce6c";
    context.fillRect((frame * 9) % 140, 65, 40, 160);
    context.fillStyle = "#ffffff";
    context.font = "20px sans-serif";
    context.fillText(`FRAME ${frame++}`, 12, 35);
  };
  draw(); recorder.start();
  const timer = window.setInterval(draw, 80);
  await new Promise(resolve => window.setTimeout(resolve, 1500));
  window.clearInterval(timer); recorder.stop();
  const blob = await completed;
  stream.getTracks().forEach(track => track.stop());
  return new Uint8Array(await blob.arrayBuffer());
}

const assets = new Map<string, { bytes: Uint8Array; mime: string }>();
const players = new Map<string, { element: HTMLVideoElement; port: MediaPort; loads: number }>();
const leases = new Set<number>();
let leaseSequence = 0;
let releases = 0;
const entries: PlaylistEntry[] = [
  { id: "landscape", ref: { kind: "local", resourceId: "1", itemId: "landscape" }, title: "横屏媒体实际解码与跨显示会话验证", availability: "unchecked" },
  { id: "portrait", ref: { kind: "local", resourceId: "2", itemId: "portrait" }, title: "竖屏媒体", availability: "unchecked" },
  { id: "audio", ref: { kind: "local", resourceId: "3", itemId: "audio" }, title: "音频与歌词", availability: "unchecked" },
];
const catalogRequests = { local: 0, external: 0 };
const catalogMode = new URLSearchParams(location.search).has("catalog");
const catalogOwner = catalogMode ? createMultimediaResourceCatalog({ personId: "fixture-person", workspaceId: "fixture-workspace", isCurrent: () => true,
  runtime: {
    async load() {
      catalogRequests.local += 1;
      return { scope: { scan_scope_id: "fixture-scope", root_display_name: "Fixture", generation: 1, activated_at_unix_ms: 1 },
        loaded_at_unix_ms: 2, database_published_at_unix_ms: null, credential_read_pending: false,
        resources: [{ entry_id: "fixture-package", resource_id: 1, record_revision: 1, credential_revision: 1,
          item_count: entries.length, package_name: "实际媒体界面验收素材", source_issue: null, status: 2,
          user_metadata_by_item_id: {}, item_summary: [],
          items: entries.map(entry => ({ item_id: entry.id, boundary_kind: "single_file", source_labels: [entry.id], llm_semantics: { name: entry.title } })),
          icon_descriptors_by_item_id: Object.fromEntries(entries.map(entry => [entry.id,
            { fallback_kind: entry.id === "audio" ? "music" : "video", has_custom_icon: false, presentation_revision: 1 }])),
        }],
      };
    },
    async externalV2Catalog() { return { modules: [{ module_id: "netmusic", display_name: "外部媒体目录名称较长时保持选择器边界",
      channels: [{ channel_id: "qq", display_name: "来源名称较长时仍可选择" }],
      resource_kinds: [{ resource_kind: "song", display_name: "歌曲", usage_pipeline: "audio" }], source_fields: [] }] }; },
    async externalV2List(request: Parameters<ResourceManagerRuntimePort["externalV2List"]>[0]) {
      catalogRequests.external += 1;
      const first = request.after_module_resource_id === null;
      return { entries: first ? [] : [{ module_id: "netmusic", module_resource_id: 11, usage_pipeline: "audio", remote_provider: "qq",
        user_display_name: null, mechanical_name: "外部媒体资源名称较长时仍保持单行省略与独立播放按钮", effective_content: { author: "只读导入元数据" },
        cover_ref: null, row_revision: 1 }], has_more: first, next_after_module_resource_id: first ? 10 : null,
        total_count: 1, source_updated_at_unix_ms: null, module_status: [] };
    },
  } as unknown as ResourceManagerRuntimePort,
}) : null;
const runtime = createMultimediaRuntime({
  createMedia(instanceId) {
    const element = document.createElement("video");
    element.muted = true;
    const port = createPersistentMediaPlayer({ element, document });
    const record = { element, port, loads: 0 };
    players.set(instanceId, record);
    return { load: source => { record.loads += 1; return port.load(source); },
      play: () => port.play(), pause: () => port.pause(), seek: time => port.seek(time),
      setVolume: volume => port.setVolume(volume), setMuted: muted => port.setMuted(muted), setRate: rate => port.setRate(rate),
      snapshot: () => port.snapshot(), subscribe: listener => port.subscribe(listener),
      attach: (target, visible) => port.attach(target, visible), dispose: () => { port.dispose(); players.delete(instanceId); } };
  },
  persistence: { load: async () => [], save: async () => undefined },
  resources: { async resolve(ref, signal) {
    if (signal.aborted || ref.kind !== "local") return { status: "unavailable", message: "request cancelled" };
    const asset = assets.get(ref.itemId);
    if (!asset) return { status: "invalid", message: "fixture not indexed" };
    const lease = ++leaseSequence;
    leases.add(lease);
    return { status: "available", resource: { ref, title: entries.find(entry => entry.id === ref.itemId)!.title, revision: "1", mimeType: asset.mime },
      source: { kind: "bytes", bytes: asset.bytes, mimeType: asset.mime, displayName: ref.itemId },
      release: () => { if (leases.delete(lease)) releases += 1; } };
  } },
});

const container = document.getElementById("root")!;
let root: Root = createRoot(container);
let mounted = true;
let currentId = runtime.module.snapshot().activeInstanceId;
let currentMode: DisplayMode = "page";
function render(mode: DisplayMode = currentMode, instanceId = currentId) {
  currentMode = mode; currentId = instanceId;
  if (!mounted) { root = createRoot(container); mounted = true; }
  root.render(<MultimediaSurface runtime={runtime} instanceId={instanceId} displayMode={mode}
    showModuleRail={mode === "page"} onDisplayModeChange={next => render(next, instanceId)}
    catalog={catalogOwner?.getSnapshot() ?? { entries, loading: false, message: null }} onUseResource={async (ref, id) => {
      const entry = entries.find(item => ref.kind === "local" && item.id === ref.itemId);
      if (!entry) throw new Error("Fixture dispatch only accepts its local indexed media");
      await runtime.module.playResourceQueue(id, { entries: [{ ...entry, ref }], context: { kind: "resource", id: entry.id, name: entry.title } });
    }} />);
}
catalogOwner?.subscribe(() => { if (mounted) render(); });
render();
const ready = Promise.all([
  fetch("/assets/audio.wav").then(response => response.arrayBuffer()).then(buffer => { assets.set("audio", { bytes: new Uint8Array(buffer), mime: "audio/wav" }); }),
  fetch("/assets/landscape.mp4").then(response => response.arrayBuffer()).then(buffer => { assets.set("landscape", { bytes: new Uint8Array(buffer), mime: "video/mp4" }); }),
  portraitBytes().then(bytes => { assets.set("portrait", { bytes, mime: "video/webm" }); }),
  runtime.module.ready,
]).then(() => true);
const api = {
  ready,
  runtime,
  render,
  players,
  catalog: catalogOwner,
  catalogRequests,
  async play(key: string, id = currentId) {
    await ready;
    const entry = entries.find(item => item.id === key)!;
    await runtime.module.playResourceQueue(id, { entries: [entry], context: { kind: "resource", id: key, name: entry.title } });
  },
  metrics() {
    return { snapshot: runtime.module.snapshot(), players: [...players].map(([id, player]) => ({
      id, loads: player.loads, currentTime: player.element.currentTime, paused: player.element.paused,
      width: player.element.videoWidth, height: player.element.videoHeight, readyState: player.element.readyState,
    })), leaseCount: leases.size, releases };
  },
  hide() { if (mounted) { root.unmount(); mounted = false; } },
  async shutdown() { api.hide(); catalogOwner?.dispose(); await runtime.dispose(); },
};
(globalThis as typeof globalThis & { multimediaVerification: typeof api }).multimediaVerification = api;
