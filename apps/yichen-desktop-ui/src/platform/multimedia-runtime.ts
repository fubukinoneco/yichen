import type { ResourceUseModuleMediaOpenResult, ResourceUseModuleOpenTicket, ResourceUseTarget } from "../../../../.tmp/yichen-contracts/index.js";
import { createMultimediaRuntime, type MultimediaRuntime } from "../modules/multimedia/runtime.js";
import { createDesktopPlaylistPersistence, createDesktopPlaylistStoreBridge } from "../modules/multimedia/adapters/desktop-playlists.js";
import { resourceKey, type DisplayMode, type ResourceRef, type ResolveResult } from "../modules/multimedia/contracts.js";
import { parseTimedText } from "../tools/timed-text/index.js";
import { fetchVideoDanmaku, videoDanmakuCuesToTimedCues } from "../tools/video-tool/danmaku.js";
import { createMultimediaResourcePort, mediaOpenedReceipt, mediaResourceRef } from "./multimedia-resource-use.js";
import { captureLocalFileMediaSeed, openModuleLocalFileMedia, type LocalFileMediaSeed } from "./local-file-media.js";
import { desktopResourceMediaRuntime, type ResourceUseModuleAcceptance } from "./resource-use.js";
import { createMultimediaResourceCatalog, type MultimediaResourceCatalog } from "./multimedia-resource-catalog.js";
import { createMediaSessionController } from "../tools/media-player/media-session-controller.js";
import { createMultimediaResourceDetails } from "./multimedia-resource-details.js";

export interface MultimediaProjectionInput {
  instanceId: string;
  presentation?: DisplayMode;
  title?: string;
}
type ProjectionHost = (input: MultimediaProjectionInput) => Promise<void>;
interface RuntimeOwner {
  personId: string;
  workspaceId: string;
  runtime: MultimediaRuntime | null;
  resources: ReturnType<typeof createMultimediaResourcePort> | null;
  catalog: MultimediaResourceCatalog | null;
  restoredIds: Set<string>;
  opening: Set<string>;
  ending: Set<string>;
  localFiles: Map<string, { instanceId: string; seed: LocalFileMediaSeed }>;
  nativeReleased: boolean;
  unsubscribe: (() => void) | null;
  systemControls: ReturnType<typeof createMediaSessionController> | null;
  failedLocalReleases: Set<() => Promise<void>>;
}

let owner: RuntimeOwner | null = null;
let scopeVersion = 0;
let projectionHost: ProjectionHost | null = null;
const listeners = new Set<() => void>();
const retired = new Set<MultimediaRuntime>();

export function subscribeMultimediaRuntimeScope(listener: () => void): () => void {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}
export function getMultimediaRuntimeScopeVersion(): number { return scopeVersion; }

export function configureMultimediaRuntimeOwner(personId: string | null, workspaceId: string | null, restoredIds: readonly string[] = []): void {
  if (owner?.personId === personId && owner?.workspaceId === workspaceId) {
    for (const id of restoredIds) owner.restoredIds.add(id);
    return;
  }
  const previous = owner;
  owner = personId && workspaceId ? { personId, workspaceId, runtime: null, resources: null, catalog: null,
    restoredIds: new Set(restoredIds), opening: new Set(), ending: new Set(), localFiles: new Map(), nativeReleased: false, unsubscribe: null, systemControls: null, failedLocalReleases: new Set() } : null;
  scopeVersion += 1;
  previous?.unsubscribe?.();
  previous?.catalog?.dispose();
  previous?.systemControls?.dispose();
  if (previous?.runtime) {
    const runtime = previous.runtime;
    retired.add(runtime);
    void runtime.dispose().then(() => retired.delete(runtime), () => undefined);
  }
  for (const listener of listeners) listener();
}

export function setMultimediaProjectionHost(host: ProjectionHost): () => void {
  projectionHost = host;
  return () => { if (projectionHost === host) projectionHost = null; };
}

function requireOwner(): RuntimeOwner {
  if (owner === null || owner.nativeReleased) throw new Error("multimedia.authentication_required");
  return owner;
}

// Call only after the native logout operation confirmed its complete media-source clear.
export function confirmMultimediaNativeOwnerReleased(personId: string | null, workspaceId: string | null): void {
  if (owner?.personId === personId && owner?.workspaceId === workspaceId) owner.nativeReleased = true;
}

function pruneLocalFiles(current: RuntimeOwner, instances = current.runtime?.module.snapshot().instances ?? []): void {
  for (const [id, input] of current.localFiles) {
    const instance = instances.find(instance => instance.id === input.instanceId);
    // Loading publishes before the candidate queue is committed.
    if (!instance || (!current.opening.has(instance.id) && !instance.queue.some(entry => entry.ref.kind === "preview" && entry.ref.id === id))) {
      current.localFiles.delete(id);
    }
  }
}

function createOwnedRuntime(current: RuntimeOwner): MultimediaRuntime {
  const tracks = new Map<string, { ref: ResourceRef; result: ResourceUseModuleMediaOpenResult }>();
  const resources = createMultimediaResourcePort({ personId: current.personId, workspaceId: current.workspaceId,
    isCurrent: () => owner === current && !current.nativeReleased,
    nativeOwnerReleased: () => current.nativeReleased,
    onOpened: (id, ref, result) => { tracks.set(id, { ref, result }); },
  });
  const runtime = createMultimediaRuntime({ resources: { resolve: (ref, signal, instanceId) => ref.kind === "preview"
    ? resolveLocalFile(current, ref, signal, instanceId) : resources.port.resolve(ref, signal, instanceId),
    async flush() {
      await resources.port.flush();
      for (const release of current.failedLocalReleases) { await release(); current.failedLocalReleases.delete(release); }
    } }, initialInstance: false,
    persistence: createDesktopPlaylistPersistence(createDesktopPlaylistStoreBridge(current)),
    details: createMultimediaResourceDetails({ isCurrent: () => owner === current && !current.nativeReleased,
      lookupLocal: ref => getDesktopMultimediaResourceCatalog().lookupLocal(ref) }),
  });
  current.resources = resources;
  current.runtime = runtime;
  current.systemControls = createMediaSessionController({ module: runtime.module, isCurrent: () => owner === current && !current.nativeReleased });
  current.unsubscribe = runtime.module.subscribe(() => {
    const instances = runtime.module.snapshot().instances;
    for (const id of tracks.keys()) if (!instances.some(instance => instance.id === id)) tracks.delete(id);
    pruneLocalFiles(current, instances);
    for (const instance of instances) {
      const metadata = tracks.get(instance.id);
      if (!metadata || instance.current?.revision !== metadata.result.source.source_id ||
        resourceKey(instance.current.ref) !== resourceKey(metadata.ref)) continue;
      tracks.delete(instance.id);
      const expected = runtime.presentation.resourceKey(instance.id);
      if (!expected || owner !== current) continue;
      const report = (error: unknown) => {
        if (owner === current && runtime.presentation.resourceKey(instance.id) === expected) {
          runtime.module.notify(error instanceof Error ? error.message : "时间文本未能载入");
        }
      };
      for (const [trackId, name, text] of [
        ["provider-lyric", "歌词.lrc", metadata.result.lyrics_lrc],
        ["provider-translation", "译词.lrc", metadata.result.lyrics_tlrc],
      ] as const) {
        if (!text) continue;
        try {
          const document = parseTimedText({ bytes: new TextEncoder().encode(text), source_name: name, format: "lrc" });
          runtime.presentation.importProvidedTrack(instance.id, trackId, name, "lyric", document, expected);
        } catch (error) { report(error); }
      }
      if (metadata.result.danmaku_cid !== null) {
        void fetchVideoDanmaku(metadata.result.danmaku_cid).then(cues => {
          if (owner !== current || runtime.presentation.resourceKey(instance.id) !== expected) return;
          runtime.presentation.importProvidedTrack(instance.id, "provider-danmaku", "视频弹幕", "danmaku", {
            format: "bilibili_xml", cues: videoDanmakuCuesToTimedCues(cues), metadata: {},
          }, expected);
        }).catch(report);
      }
    }
  });
  return runtime;
}

async function resolveLocalFile(current: RuntimeOwner, ref: Extract<ResourceRef, { kind: "preview" }>, signal: AbortSignal, instanceId: string): Promise<ResolveResult> {
  signal.throwIfAborted();
  const selected = current.localFiles.get(ref.id);
  if (owner !== current || !selected || selected.instanceId !== instanceId) throw new Error("multimedia.local_file_reference_unavailable");
  const source = await openModuleLocalFileMedia({ ...selected.seed, module_id: "system.multimedia", instance_id: instanceId,
    expected_person_id: current.personId, expected_workspace_id: current.workspaceId });
  let released = false;
  const release = async () => {
    if (released) return;
    if (!current.nativeReleased) await desktopResourceMediaRuntime.release({ module_id: "system.multimedia", workspace_id: current.workspaceId, instance_id: instanceId, source_id: source.source_id });
    released = true;
  };
  if (signal.aborted || owner !== current) {
    try { await release(); } catch { current.failedLocalReleases.add(release); }
    throw new Error("multimedia.owner_changed");
  }
  return { status: "available", resource: { ref, title: source.display_name, revision: source.source_id, mimeType: source.mime_type },
    source: { kind: "reference", sourceId: source.source_id, url: source.url, displayName: source.display_name, mimeType: source.mime_type, sizeBytes: source.size_bytes }, release };
}

export function getDesktopMultimediaRuntime(): MultimediaRuntime {
  const current = requireOwner();
  const runtime = current.runtime ?? createOwnedRuntime(current);
  for (const id of current.restoredIds) {
    if (!runtime.module.restoreInstance(id)) throw new Error("multimedia.restore_capacity_exceeded");
  }
  current.restoredIds.clear();
  return runtime;
}

export function getDesktopMultimediaResourceCatalog(): MultimediaResourceCatalog {
  const current = requireOwner();
  return current.catalog ??= createMultimediaResourceCatalog({
    personId: current.personId, workspaceId: current.workspaceId,
    isCurrent: () => owner === current && !current.nativeReleased,
  });
}

export async function restoreDesktopMultimediaInstance(instanceId: string): Promise<MultimediaRuntime> {
  const current = requireOwner();
  const runtime = getDesktopMultimediaRuntime();
  if (!runtime.module.restoreInstance(instanceId)) throw new Error("multimedia.instance_unavailable");
  await runtime.module.ready;
  if (owner !== current) throw new Error("multimedia.owner_changed");
  return runtime;
}

export async function openDesktopMultimedia(createNew = false, requestedId?: string): Promise<void> {
  const current = requireOwner();
  const runtime = getDesktopMultimediaRuntime();
  await runtime.module.ready;
  if (owner !== current || projectionHost === null) throw new Error("multimedia.projection_unavailable");
  const snapshot = runtime.module.snapshot();
  const id = (requestedId ?? (!createNew ? snapshot.activeInstanceId : "")) || runtime.module.createInstance();
  if (!id || !runtime.module.snapshot().instances.some(instance => instance.id === id)) throw new Error("multimedia.instance_capacity");
  runtime.module.selectInstance(id);
  try { await projectionHost({ instanceId: id }); }
  catch (error) {
    if (!snapshot.instances.some(instance => instance.id === id)) runtime.module.destroyInstance(id);
    throw error;
  }
}

export async function openMultimediaResourceTicket(ticket: ResourceUseModuleOpenTicket, target: ResourceUseTarget, acceptance?: ResourceUseModuleAcceptance) {
  if (ticket.module_id !== "system.multimedia" || ticket.source.kind !== "media") throw new Error("resource.use_module_ticket_mismatch");
  const current = requireOwner();
  const runtime = getDesktopMultimediaRuntime();
  await runtime.module.ready;
  if (owner !== current || projectionHost === null) throw new Error("multimedia.projection_unavailable");
  const snapshot = runtime.module.snapshot();
  let id = ticket.requested_instance_id;
  if (ticket.instance_policy === "existing") {
    if (!id || !snapshot.instances.some(instance => instance.id === id)) throw new Error("multimedia.instance_unavailable");
  } else if (ticket.instance_policy === "always_create") {
    id = runtime.module.createInstance();
  } else {
    id ??= snapshot.activeInstanceId || runtime.module.createInstance();
  }
  if (!id || !runtime.module.snapshot().instances.some(instance => instance.id === id)) throw new Error("multimedia.instance_capacity");
  if (current.opening.has(id)) throw new Error("resource.use_module_open_in_progress");
  const instanceId = id;
  const created = !snapshot.instances.some(instance => instance.id === instanceId);
  const ref = mediaResourceRef(target);
  const resources = current.resources!;
  current.opening.add(instanceId);
  let entry: ReturnType<typeof resources.accept> | undefined;
  try {
    entry = resources.accept(ticket, instanceId, ref, acceptance);
    runtime.module.selectInstance(instanceId);
    await projectionHost({ instanceId, title: ticket.source.display_name });
    if (owner !== current) throw new Error("multimedia.owner_changed");
    const entries = ticket.source.queue.map((item, index) => ({ id: `resource-entry-${index + 1}`,
      ref: mediaResourceRef(item.target), title: item.title, availability: "unchecked" as const }));
    const selected = entries.find(item => resourceKey(item.ref) === resourceKey(ref));
    if (!selected) throw new Error("resource.use_module_ticket_mismatch");
    if (target.kind === "local" && (created || snapshot.instances.find(instance => instance.id === instanceId)?.context === null)) {
      runtime.module.repeat(instanceId, "all");
    }
    await runtime.module.playResourceQueue(instanceId, { entries, startEntryId: selected.id,
      context: { kind: entries.length > 1 ? "folder" : "resource", id: ticket.source_id, name: ticket.source.display_name },
    });
    const playing = runtime.module.snapshot().instances.find(instance => instance.id === instanceId)?.current;
    if (owner !== current || entry.opened === null || playing?.revision !== entry.opened.source.source_id ||
      resourceKey(playing.ref) !== resourceKey(ref)) throw new Error("resource.use_module_open_unconfirmed");
    return mediaOpenedReceipt(instanceId, entry.opened);
  } catch (error) {
    if (created) runtime.module.destroyInstance(instanceId);
    throw error;
  } finally {
    current.opening.delete(instanceId);
    pruneLocalFiles(current);
    if (entry) resources.forget(instanceId, ref, entry);
  }
}

export async function openMultimediaLocalFile(seed: LocalFileMediaSeed): Promise<void> {
  const current = requireOwner();
  const runtime = getDesktopMultimediaRuntime();
  await runtime.module.ready;
  if (owner !== current || !projectionHost) throw new Error("multimedia.projection_unavailable");
  const snapshot = runtime.module.snapshot();
  const instanceId = snapshot.activeInstanceId || runtime.module.createInstance();
  if (!instanceId) throw new Error("multimedia.instance_capacity");
  if (current.opening.has(instanceId)) throw new Error("resource.use_module_open_in_progress");
  current.opening.add(instanceId);
  const id = `local-file-${crypto.randomUUID()}`;
  try {
    await projectionHost({ instanceId });
    if (owner !== current) throw new Error("multimedia.owner_changed");
    current.localFiles.set(id, { instanceId, seed: captureLocalFileMediaSeed(seed) });
    await runtime.module.playEntries(instanceId, [{ id, ref: { kind: "preview", id }, title: "本地媒体", availability: "unchecked" }], id);
    const playing = runtime.module.snapshot().instances.find(instance => instance.id === instanceId)?.current;
    if (playing?.ref.kind !== "preview" || playing.ref.id !== id || owner !== current) throw new Error("multimedia.local_file_open_unconfirmed");
  } catch (error) {
    current.localFiles.delete(id);
    if (!snapshot.instances.some(instance => instance.id === instanceId)) runtime.module.destroyInstance(instanceId);
    throw error;
  } finally {
    current.opening.delete(instanceId);
    pruneLocalFiles(current);
  }
}

export async function flushDesktopMultimedia(): Promise<void> {
  const failures: unknown[] = [];
  const operations = [...retired].map(async runtime => { await runtime.dispose(); retired.delete(runtime); });
  if (owner?.runtime) operations.push(owner.runtime.module.flush());
  for (const result of await Promise.allSettled(operations)) if (result.status === "rejected") failures.push(result.reason);
  if (failures.length) throw failures[0];
}

export async function holdDesktopMultimediaForExit(): Promise<{ release(): void }> {
  const current = owner;
  if (!current?.runtime) return { release() {} };
  const hold = await current.runtime.holdForExit();
  if (owner !== current || current.nativeReleased) {
    hold.release();
    throw new Error("multimedia.owner_changed");
  }
  return hold;
}

export function assertDesktopMultimediaCanEnd(instanceId: string, expectedScope: number): MultimediaRuntime {
  const current = requireOwner();
  const runtime = current.runtime;
  if (scopeVersion !== expectedScope || !runtime || current.opening.has(instanceId) || runtime.module.isExitHeld()) {
    throw new Error("multimedia.instance_busy_or_changed");
  }
  if (!current.ending.has(instanceId) && !runtime.module.snapshot().instances.some(instance => instance.id === instanceId)) throw new Error("multimedia.instance_unavailable");
  return runtime;
}

// Only the explicit end-instance confirmation calls this, never a view close or exit preparation.
export async function endDesktopMultimediaInstance(instanceId: string, expectedScope: number): Promise<void> {
  const runtime = assertDesktopMultimediaCanEnd(instanceId, expectedScope);
  const current = requireOwner();
  current.ending.add(instanceId);
  if (runtime.module.snapshot().instances.some(instance => instance.id === instanceId)) runtime.module.destroyInstance(instanceId);
  if (runtime.module.snapshot().instances.some(instance => instance.id === instanceId)) throw new Error("multimedia.instance_end_failed");
  await runtime.module.flush();
  current.ending.delete(instanceId);
}
