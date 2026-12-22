import {
  RESERVED_MESSAGE,
  resourceKey,
  type DisplayMode,
  type InstanceSnapshot,
  type MediaPort,
  type MediaSnapshot,
  type MediaSource,
  type ModulePort,
  type ModuleSnapshot,
  type Playlist,
  type PlaylistEntry,
  type PlaylistPersistence,
  type RecentEntry,
  type RepeatMode,
  type ResourceInfo,
  type ResourcePort,
  type ResourceRef,
  type ResolveResult,
  type TextDraft,
  type TextPort,
} from "../contracts.js";
import { ShuffleRound } from "./shuffle-round.js";

const MAX_INSTANCES = 5;
const MAX_PLAYLISTS = 100;
const MAX_ENTRIES = 1000;
const MAX_TOTAL_ENTRIES = 10000;
const MAX_RECENT = 100;
const MODES = new Set<DisplayMode>(["page", "compact", "audio", "study"]);
const REPEATS = new Set<RepeatMode>(["sequence", "all", "one", "shuffle"]);
const EXIT_HOLD_MESSAGE = "正在准备退出，暂不接受修改";

export interface MultimediaModuleOptions {
  createMedia(instanceId: string): MediaPort;
  resources: ResourcePort;
  text: TextPort;
  persistence?: PlaylistPersistence | undefined;
  initialPlaylists?: Playlist[] | undefined;
  initialInstance?: boolean | undefined;
  random?: (() => number) | undefined;
}

export type MultimediaModule = ModulePort & {
  readonly ready: Promise<void>;
  flush(): Promise<void>;
  holdForExit(timeoutMs?: number): Promise<MultimediaExitHold>;
  isExitHeld(): boolean;
};

export interface MultimediaExitHold { release(): void; }

interface Lease {
  release?: (() => void | Promise<void>) | undefined;
  released: boolean;
  releasing?: Promise<void> | undefined;
}

interface Instance {
  id: string;
  name: string;
  mode: DisplayMode;
  core: MediaPort;
  media: MediaSnapshot;
  unsubscribe: () => void;
  draft: TextDraft;
  note: string;
  current: ResourceInfo | null;
  queue: PlaylistEntry[];
  currentEntryId: string | null;
  context: InstanceSnapshot["context"];
  repeat: RepeatMode;
  shuffle: ShuffleRound;
  loading: boolean;
  message: string | null;
  generation: number;
  intent: number;
  desiredPlaying: boolean;
  controller: AbortController | null;
  lease: Lease | null;
  source: MediaSource | null;
  acceptedMedia: MediaSnapshot | null;
  decoderIsAccepted: boolean;
  activation: number;
  openFailure: unknown;
  leases: Set<Lease>;
  registered: boolean;
  destroyed: boolean;
  projectionId: string | null;
}

function record(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function text(value: unknown, max: number): string {
  return typeof value === "string" ? value.trim().slice(0, max) : "";
}

function identifier(value: unknown): string | null {
  if (typeof value !== "string" || !value.trim() || value.length > 512) return null;
  return value;
}

function readRef(value: unknown): ResourceRef | null {
  if (!record(value)) return null;
  if (value.kind === "preview") {
    const id = identifier(value.id);
    return id ? { kind: "preview", id } : null;
  }
  if (value.kind === "local") {
    const resourceId = identifier(value.resourceId);
    const itemId = identifier(value.itemId);
    return resourceId && itemId ? { kind: "local", resourceId, itemId } : null;
  }
  if (value.kind === "external") {
    const providerId = identifier(value.providerId);
    const resourceId = identifier(value.resourceId);
    return providerId && resourceId ? { kind: "external", providerId, resourceId } : null;
  }
  return null;
}

function cover(value: unknown): string | undefined {
  const candidate = text(value, 2048);
  if (!candidate || /^(?:blob|data|javascript|file):/i.test(candidate)) return undefined;
  return candidate;
}

function cloneEntry(entry: PlaylistEntry): PlaylistEntry {
  return { ...entry, ref: { ...entry.ref } };
}

function clonePlaylists(playlists: Playlist[]): Playlist[] {
  return playlists.map((playlist) => ({ ...playlist, entries: playlist.entries.map(cloneEntry) }));
}

function freeze<T>(value: T): T {
  if (value && typeof value === "object" && !Object.isFrozen(value)) {
    Object.freeze(value);
    for (const child of Object.values(value)) freeze(child);
  }
  return value;
}

function message(error: unknown): string {
  return text(error instanceof Error ? error.message : error, 600) || "操作未能完成，请重试";
}

function readResource(value: ResourceInfo): ResourceInfo {
  const ref = readRef(value.ref);
  if (!ref) throw new Error("资源服务返回了无效引用");
  const result: ResourceInfo = {
    ref,
    title: text(value.title, 300) || "未命名资源",
    revision: text(value.revision, 256),
  };
  const subtitle = text(value.subtitle, 500);
  const image = cover(value.cover);
  const mimeType = text(value.mimeType, 128);
  const location = text(value.location, 500);
  if (subtitle) result.subtitle = subtitle;
  if (image) result.cover = image;
  if (mimeType) result.mimeType = mimeType;
  if (location) result.location = location;
  return result;
}

export function createMultimediaModule(options: MultimediaModuleOptions): MultimediaModule {
  const random = options.random ?? Math.random;
  const namespace = `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
  let sequence = 0;
  let instanceSequence = 0;
  let disposed = false;
  let notice: string | null = null;
  let instances: Instance[] = [];
  let activeInstanceId = "";
  let playlists: Playlist[] = [];
  let recent: RecentEntry[] = [];
  let cached: ModuleSnapshot;
  let hydrated = !options.persistence;
  let dirtyBeforeHydrate = false;
  let persistenceTail = Promise.resolve();
  let persistenceFailure: Error | null = null;
  const touchedBeforeHydrate = new Set<string>();
  const listeners = new Set<() => void>();
  const transportListeners = new Set<(instanceId: string) => void>();
  const failedReleases = new Set<Lease>();
  const pendingReleases = new Set<Promise<void>>();
  const pendingActions = new Set<Promise<unknown>>();
  let exitHold: { resume: Map<Instance, boolean>; released: boolean } | null = null;

  function nextId(prefix: string, occupied: Set<string>): string {
    let id: string;
    do id = `${prefix}-${namespace}-${++sequence}`;
    while (occupied.has(id));
    return id;
  }

  function sanitizeEntries(value: unknown, limit = MAX_ENTRIES, dedupe = false): PlaylistEntry[] {
    if (!Array.isArray(value)) return [];
    const ids = new Set<string>();
    const refs = new Set<string>();
    const entries: PlaylistEntry[] = [];
    for (const item of value.slice(0, MAX_ENTRIES)) {
      if (entries.length >= limit) break;
      if (!record(item)) continue;
      const ref = readRef(item.ref);
      if (!ref) continue;
      const key = resourceKey(ref);
      if (dedupe && refs.has(key)) continue;
      refs.add(key);
      const suppliedId = identifier(item.id);
      const id = suppliedId && !ids.has(suppliedId) ? suppliedId : nextId("entry", ids);
      ids.add(id);
      const availability = item.availability;
      const entry: PlaylistEntry = {
        id,
        ref,
        title: text(item.title, 300) || "未命名资源",
        availability: availability === "available" || availability === "invalid" || availability === "unavailable"
          ? availability : "unchecked",
      };
      const subtitle = text(item.subtitle, 500);
      const image = cover(item.cover);
      const revision = text(item.resourceRevision, 256);
      const error = text(item.message, 600);
      if (subtitle) entry.subtitle = subtitle;
      if (image) entry.cover = image;
      if (revision) entry.resourceRevision = revision;
      if (error) entry.message = error;
      entries.push(entry);
    }
    return entries;
  }

  function sanitizePlaylists(value: unknown): Playlist[] {
    if (!Array.isArray(value)) throw new Error("歌单数据格式不正确，已保留当前歌单");
    const ids = new Set<string>();
    const result: Playlist[] = [];
    let budget = MAX_TOTAL_ENTRIES;
    for (const item of value.slice(0, MAX_PLAYLISTS)) {
      if (!record(item)) continue;
      const suppliedId = identifier(item.id);
      const id = suppliedId && !ids.has(suppliedId) ? suppliedId : nextId("playlist", ids);
      ids.add(id);
      const entries = sanitizeEntries(item.entries, Math.min(MAX_ENTRIES, budget), true);
      budget -= entries.length;
      result.push({ id, name: text(item.name, 80) || "未命名歌单", entries });
    }
    return result;
  }

  function publish(): void {
    cached = freeze({
      instances: instances.map((instance): InstanceSnapshot => ({
        id: instance.id,
        generation: instance.generation,
        name: instance.name,
        mode: instance.mode,
        media: { ...instance.media },
        current: instance.current ? { ...instance.current, ref: { ...instance.current.ref } } : null,
        queue: instance.queue.map(cloneEntry),
        currentEntryId: instance.currentEntryId,
        context: instance.context ? { ...instance.context } : null,
        repeat: instance.repeat,
        note: instance.note,
        loading: instance.loading,
        switchingSource: instance.loading && !instance.decoderIsAccepted,
        desiredPlaying: instance.desiredPlaying,
        message: instance.message,
      })),
      activeInstanceId,
      playlists: clonePlaylists(playlists),
      recent: recent.map((entry) => ({ ...entry, ref: { ...entry.ref },
        ...(entry.context === undefined ? {} : { context: entry.context ? { ...entry.context } : null }) })),
      notice,
    });
    for (const listener of listeners) {
      try { listener(); } catch { /* A broken projection cannot interrupt another subscriber. */ }
    }
  }

  function fail(error: unknown, instance?: Instance): void {
    if (disposed || instance?.destroyed) return;
    notice = message(error);
    if (instance) instance.message = notice;
    publish();
  }

  function requireInstance(id: string): Instance {
    const instance = instances.find((candidate) => candidate.id === id);
    if (!instance) throw new Error("多媒体实例不存在");
    return instance;
  }

  function requirePlaylist(id: string): Playlist {
    const playlist = playlists.find((candidate) => candidate.id === id);
    if (!playlist) throw new Error("歌单不存在");
    return playlist;
  }

  function action<T>(work: () => T, fallback: T, instanceId?: string, displayOnly = false): T {
    if (disposed) return fallback;
    if (exitHold && !displayOnly) {
      if (notice !== EXIT_HOLD_MESSAGE) fail(EXIT_HOLD_MESSAGE, instances.find(instance => instance.id === instanceId));
      return fallback;
    }
    try { return work(); }
    catch (error) {
      fail(error, instances.find((instance) => instance.id === instanceId));
      return fallback;
    }
  }

  function acceptedAction<T>(work: () => Promise<T>): Promise<T> {
    let resolve!: (value: T | PromiseLike<T>) => void;
    let reject!: (reason: unknown) => void;
    const pending = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
    pendingActions.add(pending);
    void pending.then(() => { pendingActions.delete(pending); }, () => { pendingActions.delete(pending); });
    try { void work().then(resolve, reject); } catch (error) { reject(error); }
    return pending;
  }

  function asyncAction(id: string, work: (instance: Instance) => Promise<void>): Promise<void> {
    if (disposed) return Promise.resolve();
    if (exitHold) {
      if (notice !== EXIT_HOLD_MESSAGE) fail(EXIT_HOLD_MESSAGE, instances.find(instance => instance.id === id));
      return Promise.resolve();
    }
    return acceptedAction(async () => {
      let instance: Instance | undefined;
      try {
        instance = requireInstance(id);
        await work(instance);
      } catch (error) { fail(error, instance); }
    });
  }

  function persist(changedIds: string[]): void {
    if (!options.persistence) return;
    if (!hydrated) {
      dirtyBeforeHydrate = true;
      changedIds.forEach((id) => touchedBeforeHydrate.add(id));
      return;
    }
    const payload = clonePlaylists(playlists);
    persistenceTail = persistenceTail.then(async () => {
      try { await options.persistence!.save(payload); persistenceFailure = null; }
      catch (error) { persistenceFailure = new Error(`歌单保存失败：${message(error)}`); fail(persistenceFailure); }
    });
  }

  function release(lease: Lease | null, instance?: Instance): void {
    if (!lease || lease.released || lease.releasing) return;
    const pending = Promise.resolve().then(() => lease.release?.()).then(() => {
      lease.released = true;
      failedReleases.delete(lease);
      instance?.leases.delete(lease);
    }).catch((error) => {
      failedReleases.add(lease);
      fail(new Error(`媒体源释放失败：${message(error)}`), instance);
    }).finally(() => {
      lease.releasing = undefined;
      pendingReleases.delete(pending);
    });
    lease.releasing = pending;
    pendingReleases.add(pending);
  }

  function pause(instance: Instance): void {
    instance.core.pause();
    instance.media = { ...instance.core.snapshot() };
  }

  function controlled(instance: Instance): void {
    for (const listener of transportListeners) { try { listener(instance.id); } catch { /* Host controls are optional. */ } }
  }

  function stopCandidate(instance: Instance): number {
    instance.generation += 1;
    instance.intent += 1;
    instance.controller?.abort();
    instance.controller = null;
    instance.loading = false;
    if (!instance.decoderIsAccepted) pause(instance);
    for (const lease of instance.leases) if (lease !== instance.lease) release(lease, instance);
    return instance.generation;
  }

  function cancel(instance: Instance): number {
    stopCandidate(instance);
    instance.activation += 1;
    try { pause(instance); }
    finally {
      for (const lease of instance.leases) release(lease, instance);
      instance.lease = null;
      instance.source = null;
      instance.acceptedMedia = null;
      instance.decoderIsAccepted = false;
    }
    return instance.generation;
  }

  function alive(instance: Instance, generation: number): boolean {
    return !disposed && !instance.destroyed && instance.generation === generation;
  }

  function retireCandidates(instance: Instance): Promise<void> | null {
    const candidates = [...instance.leases].filter(lease => lease !== instance.lease && !lease.released);
    if (!candidates.length) return null;
    for (const lease of candidates) release(lease, instance);
    return Promise.all(candidates.map(lease => lease.releasing)).then(() => {
      if (candidates.some(lease => !lease.released)) throw new Error("前一媒体来源尚未释放，请重试清理");
    });
  }

  function refresh(ref: ResourceRef, patch: Partial<PlaylistEntry>): void {
    const key = resourceKey(ref);
    const changedPlaylists: string[] = [];
    function update(entries: PlaylistEntry[]): PlaylistEntry[] {
      return entries.map((entry) => resourceKey(entry.ref) === key ? { ...entry, ...patch } : entry);
    }
    for (const instance of instances) {
      instance.queue = update(instance.queue);
      if (instance.current && resourceKey(instance.current.ref) === key && patch.availability === "available") {
        instance.current = {
          ...instance.current,
          ref: patch.ref ?? instance.current.ref,
          title: patch.title ?? instance.current.title,
          subtitle: patch.subtitle,
          cover: patch.cover,
          revision: instance.current.revision,
        };
      }
    }
    playlists = playlists.map((playlist) => {
      if (!playlist.entries.some((entry) => resourceKey(entry.ref) === key)) return playlist;
      changedPlaylists.push(playlist.id);
      return { ...playlist, entries: update(playlist.entries) };
    });
    if (changedPlaylists.length) persist(changedPlaylists);
  }

  function remember(resource: ResourceInfo, context: InstanceSnapshot["context"]): void {
    const key = resourceKey(resource.ref);
    recent = [{ ref: { ...resource.ref }, title: resource.title, playedAt: Date.now(), context: context ? { ...context } : null },
      ...recent.filter((entry) => resourceKey(entry.ref) !== key)].slice(0, MAX_RECENT);
  }

  async function playLoaded(instance: Instance, generation: number, rememberSource = true): Promise<void> {
    if (!alive(instance, generation) || !instance.desiredPlaying) return;
    const intent = instance.intent;
    try {
      await instance.core.play();
      if (!alive(instance, generation)) return;
      if (!instance.desiredPlaying) { pause(instance); publish(); return; }
      if (intent !== instance.intent) return;
      instance.media = { ...instance.core.snapshot() };
      instance.message = null;
      if (rememberSource && instance.current) remember(instance.current, instance.context);
      publish();
    } catch (error) {
      if (!alive(instance, generation) || intent !== instance.intent) return;
      instance.desiredPlaying = false;
      pause(instance);
      fail(new Error(`播放未能开始：${message(error)}`), instance);
    }
  }

  function candidates(instance: Instance, start: number, direction: -1 | 1, wrap: boolean): string[] {
    const result: string[] = [];
    const size = instance.queue.length;
    for (let offset = 0; offset < size; offset += 1) {
      let index = start + offset * direction;
      if (wrap) index = ((index % size) + size) % size;
      else if (index < 0 || index >= size) break;
      const entry = instance.queue[index];
      if (entry) result.push(entry.id);
    }
    return result;
  }

  async function replaceQueue(instance: Instance, queue: PlaylistEntry[], context: InstanceSnapshot["context"], startId: string): Promise<boolean> {
    const round = new ShuffleRound(queue.map(entry => entry.id), null, random);
    const ids = instance.repeat === "shuffle" ? [startId, ...round.candidates(1).filter(id => id !== startId)] : null;
    const start = queue.findIndex(entry => entry.id === startId);
    const ordered = ids ?? (instance.repeat === "all" ? [...queue.slice(start), ...queue.slice(0, start)] : queue.slice(start)).map(entry => entry.id);
    return open(instance, ordered, true, { queue, context, round });
  }

  function rollbackPlaybackIntent(instance: Instance, fallback: Readonly<{ revision: number; playing: boolean }>): boolean {
    return instance.intent === fallback.revision ? fallback.playing : instance.desiredPlaying;
  }

  async function restoreAccepted(instance: Instance, generation: number, fallback: Readonly<{ revision: number; playing: boolean }>): Promise<boolean> {
    const source = instance.source, lease = instance.lease, checkpoint = instance.acceptedMedia;
    if (!source || !lease || lease.released || !checkpoint || !alive(instance, generation)) return false;
    const activation = ++instance.activation;
    try {
      await instance.core.load(source, { readiness: "playable" });
      if (!alive(instance, generation) || activation !== instance.activation) return false;
      const duration = instance.core.snapshot().duration;
      const position = Math.max(0, duration === null ? checkpoint.currentTime : Math.min(checkpoint.currentTime, duration));
      if (position > 0) instance.core.seek(position);
      instance.core.setVolume(checkpoint.volume);
      instance.core.setMuted(checkpoint.muted);
      instance.core.setRate(checkpoint.rate);
      instance.decoderIsAccepted = true;
      instance.desiredPlaying = rollbackPlaybackIntent(instance, fallback) && checkpoint.status !== "ended";
      if (instance.desiredPlaying) await playLoaded(instance, generation, false);
      else pause(instance);
      return true;
    } catch (error) {
      if (!alive(instance, generation) || activation !== instance.activation) return false;
      instance.desiredPlaying = false;
      instance.decoderIsAccepted = false;
      try { pause(instance); } catch { /* Preserve the actual restore failure. */ }
      instance.media = { ...instance.core.snapshot(), status: "error", error: `原媒体未能恢复：${message(error)}` };
      instance.source = null;
      instance.lease = null;
      release(lease, instance);
      fail(instance.media.error, instance);
      return false;
    }
  }

  function interruptCandidate(instance: Instance): Promise<boolean> {
    const generation = stopCandidate(instance);
    if (!instance.decoderIsAccepted && instance.source) {
      instance.loading = true;
      return acceptedAction(async () => {
        const restored = await restoreAccepted(instance, generation, { revision: instance.intent, playing: instance.desiredPlaying });
        if (alive(instance, generation)) { instance.loading = false; publish(); }
        return restored;
      });
    }
    return Promise.resolve(instance.decoderIsAccepted);
  }

  async function open(instance: Instance, ids: string[], autoplay = true, replacement?: {
    queue: PlaylistEntry[]; context: InstanceSnapshot["context"]; round: ShuffleRound;
  }): Promise<boolean> {
    const queue = replacement?.queue ?? instance.queue.map(cloneEntry);
    const reflect = (ref: ResourceRef, patch: Partial<PlaylistEntry>) => {
      const key = resourceKey(ref);
      for (let index = 0; index < queue.length; index++) if (resourceKey(queue[index]!.ref) === key) queue[index] = { ...queue[index]!, ...patch };
      refresh(ref, patch);
    };
    const context = replacement?.context ?? instance.context;
    const round = replacement?.round ?? instance.shuffle.clone();
    const oldDesired = instance.desiredPlaying;
    const generation = stopCandidate(instance);
    const initialIntent = instance.intent;
    const fallback = { revision: initialIntent, playing: oldDesired };
    instance.desiredPlaying = autoplay;
    instance.openFailure = null;
    instance.message = null;
    instance.loading = true;
    const controller = new AbortController();
    instance.controller = controller;
    publish();
    if (!instance.decoderIsAccepted && instance.source) {
      // Start recovery before resolving a replacement; a stale completion never loads a source.
      void acceptedAction(async () => { await restoreAccepted(instance, generation, fallback); if (alive(instance, generation)) publish(); });
    }
    for (const id of ids) {
      if (!alive(instance, generation)) return false;
      try { const retiring = retireCandidates(instance); if (retiring) await retiring; }
      catch (error) { instance.openFailure = error; fail(error, instance); break; }
      if (!alive(instance, generation)) return false;
      const entry = queue.find((candidate) => candidate.id === id);
      if (!entry) continue;
      if (instance.repeat === "shuffle") round.attempted(id);
      let result: ResolveResult;
      try { result = await options.resources.resolve({ ...entry.ref }, controller.signal, instance.id); }
      catch (error) {
        if (!alive(instance, generation)) return false;
        result = { status: "unavailable", message: message(error) };
      }
      if (!alive(instance, generation)) {
        if (result.status === "available") release({ release: result.release, released: false }, instance);
        return false;
      }
      if (result.status !== "available") {
        const error = result.status === "reserved" ? RESERVED_MESSAGE : text(result.message, 600) || "资源暂时不可用";
        reflect(entry.ref, { availability: result.status === "invalid" ? "invalid" : "unavailable", message: error });
        fail(error, instance);
        instance.openFailure = new Error(error);
        continue;
      }
      const lease: Lease = { release: result.release, released: false };
      instance.leases.add(lease);
      let source: MediaSource;
      let resource: ResourceInfo;
      try {
        resource = readResource(result.resource);
        if (resourceKey(resource.ref) !== resourceKey(entry.ref)) throw new Error("资源服务返回的来源与请求不一致");
        source = result.source.kind === "bytes" ? { ...result.source, bytes: result.source.bytes.slice() } : { ...result.source };
      }
      catch (error) {
        release(lease, instance);
        instance.openFailure = error;
        reflect(entry.ref, { availability: "unavailable", message: message(error) });
        fail(error, instance);
        continue;
      }
      let loaded = false;
      try {
        // The shared media port supersedes its own older source/play work.
        // Never await an old operation or touch the core from a stale completion.
        if (instance.decoderIsAccepted) instance.acceptedMedia = { ...instance.core.snapshot() };
        instance.decoderIsAccepted = false;
        instance.activation += 1;
        await instance.core.load(source, { readiness: "playable" });
        if (!alive(instance, generation)) return false;
        // Source creation alone is not a successful module handoff. Commit its
        // resource-use receipt only after the actual decoder accepts this source.
        await result.accept?.();
        if (!alive(instance, generation)) return false;
        const oldLease = instance.lease;
        instance.lease = lease;
        instance.source = source;
        instance.decoderIsAccepted = true;
        instance.acceptedMedia = { ...instance.core.snapshot() };
        instance.queue = queue;
        instance.context = context;
        instance.shuffle = round;
        instance.current = resource;
        instance.currentEntryId = id;
        if (instance.repeat === "shuffle") instance.shuffle.accepted(id);
        instance.loading = false;
        instance.controller = null;
        if (instance.intent === initialIntent) instance.desiredPlaying = autoplay;
        instance.media = { ...instance.core.snapshot() };
        reflect(entry.ref, { ref: resource.ref, title: resource.title, subtitle: resource.subtitle,
          cover: resource.cover, resourceRevision: resource.revision, availability: "available", message: undefined });
        if (oldLease !== lease) release(oldLease, instance);
        loaded = true;
        publish();
        if (instance.desiredPlaying) await playLoaded(instance, generation);
        else { pause(instance); publish(); }
      } catch (error) {
        if (alive(instance, generation)) {
          instance.openFailure = error;
          const unknown = error !== null && typeof error === "object" && "resourceUseAcceptance" in error;
          if (!unknown) reflect(resource.ref, { availability: "unavailable", message: message(error) });
          fail(new Error(unknown ? "资源接受结果未知，未重放或改写该次结果" : `媒体载入失败：${message(error)}`), instance);
          if (instance.source && await restoreAccepted(instance, generation, fallback)) {
            instance.message = unknown ? "资源接受结果未知，已恢复原媒体；未重放或改写该次结果" : `新媒体未能载入，已恢复原媒体：${message(error)}`;
          }
        }
      } finally {
        if (instance.lease !== lease) release(lease, instance);
      }
      if (!alive(instance, generation) || loaded) return loaded;
      // An unknown acceptance is a historical uncertainty, not a new failed use.
      if (instance.openFailure && typeof instance.openFailure === "object" && "resourceUseAcceptance" in instance.openFailure) break;
    }
    if (!alive(instance, generation)) return false;
    instance.loading = false;
    instance.controller = null;
    if (instance.current && instance.source && instance.lease) {
      instance.desiredPlaying = rollbackPlaybackIntent(instance, fallback) && instance.media.status !== "ended";
      publish();
      return false;
    }
    if (!instance.current) {
      instance.queue = queue; instance.context = context; instance.shuffle = round;
      instance.currentEntryId = null;
    }
    instance.desiredPlaying = false;
    const failedRestore = instance.current && !instance.source ? instance.media.error : null;
    pause(instance);
    if (failedRestore) instance.media = { ...instance.media, status: "error", error: failedRestore };
    // Keep an integration's exact reserved notice rather than replacing it with
    // a generic queue error after the finite scan finishes.
    fail(failedRestore || (instance.openFailure !== null && typeof instance.openFailure === "object" && "resourceUseAcceptance" in instance.openFailure
      ? "资源接受结果未知，当前没有可恢复的原媒体；未重放或改写该次结果"
      : instance.message === RESERVED_MESSAGE ? RESERVED_MESSAGE : "队列中没有可播放的资源"), instance);
    return false;
  }

  async function advance(instance: Instance, direction: -1 | 1, automatic = false): Promise<void> {
    if (!instance.queue.length) throw new Error("当前播放队列为空");
    if (instance.repeat === "shuffle") {
      const ids = instance.shuffle.candidates(direction);
      if (!ids.length) {
        if (automatic) { instance.desiredPlaying = false; publish(); }
        else fail(direction > 0 ? "本轮随机播放已结束" : "没有更早的随机播放记录", instance);
        return;
      }
      await open(instance, ids);
      return;
    }
    const index = instance.queue.findIndex((entry) => entry.id === instance.currentEntryId);
    let start = index < 0 ? 0 : index + direction;
    if (automatic && instance.repeat === "one" && index >= 0) start = index;
    if (instance.repeat === "all") start = ((start % instance.queue.length) + instance.queue.length) % instance.queue.length;
    if (start < 0 || start >= instance.queue.length) {
      if (automatic) { instance.desiredPlaying = false; publish(); }
      else fail(direction > 0 ? "已经是队列末尾" : "已经是队列开头", instance);
      return;
    }
    await open(instance, candidates(instance, start, direction,
      instance.repeat === "all" || (automatic && instance.repeat === "one")));
  }

  function onMedia(instance: Instance, state: MediaSnapshot): void {
    if (disposed || instance.destroyed) return;
    try {
      const ended = state.status === "ended" && instance.media.status !== "ended";
      instance.media = { ...state };
      if (instance.decoderIsAccepted) instance.acceptedMedia = { ...state };
      if (!instance.registered) return;
      if (exitHold) {
        if (state.status === "playing") pause(instance);
        publish();
        return;
      }
      if (state.status === "error" && !instance.loading) {
        instance.desiredPlaying = false;
        if (instance.current) refresh(instance.current.ref, { availability: "unavailable", message: state.error || "媒体播放失败" });
        release(instance.lease, instance);
        instance.lease = null;
        instance.source = null;
        instance.decoderIsAccepted = false;
        fail(state.error || "媒体播放失败", instance);
      } else publish();
      if (ended && !instance.loading && instance.desiredPlaying && instance.currentEntryId) {
        void asyncAction(instance.id, (current) => advance(current, 1, true));
      }
    } catch (error) { fail(error, instance); }
  }

  function makeInstance(restoredId?: string): Instance {
    let ordinal = ++instanceSequence;
    let id = restoredId ?? `multimedia-instance-${ordinal}`;
    while (restoredId === undefined && instances.some(instance => instance.id === id)) {
      ordinal = ++instanceSequence;
      id = `multimedia-instance-${ordinal}`;
    }
    const core = options.createMedia(id);
    let instance: Instance;
    try {
      const draft = options.text.create(id);
      instance = {
        id, name: `实例 ${ordinal}`, mode: "page", core, media: { ...core.snapshot() },
        unsubscribe: () => undefined, draft, note: draft.getText(), current: null,
        queue: [], currentEntryId: null, context: null, repeat: "sequence", shuffle: new ShuffleRound([], null, random), loading: false,
        message: null, generation: 0, intent: 0, desiredPlaying: false,
        controller: null, lease: null, source: null, acceptedMedia: null, decoderIsAccepted: false, activation: 0, openFailure: null,
        leases: new Set(), registered: false, destroyed: false, projectionId: null,
      };
      instance.unsubscribe = core.subscribe((state) => onMedia(instance, state));
    } catch (error) {
      try { core.dispose(); } catch { /* Preserve the setup failure. */ }
      throw error;
    }
    return instance;
  }

  function cleanup(instance: Instance): void {
    instance.destroyed = true;
    instance.registered = false;
    instance.generation += 1;
    instance.intent += 1;
    instance.desiredPlaying = false;
    instance.controller?.abort();
    instance.controller = null;
    instance.loading = false;
    try { instance.unsubscribe(); } catch (error) { fail(error); }
    for (const lease of instance.leases) release(lease, instance);
    instance.lease = null;
    try { instance.core.dispose(); } catch (error) { fail(error); }
    instance.media = { ...instance.media, status: "disposed" };
  }

  function validName(name: string): string {
    const result = text(name, 80);
    if (!result) throw new Error("请输入歌单名称");
    return result;
  }

  function move(entries: PlaylistEntry[], id: string, direction: -1 | 1): boolean {
    if (direction !== -1 && direction !== 1) throw new Error("条目移动方向无效");
    const index = entries.findIndex((entry) => entry.id === id);
    if (index < 0) throw new Error("播放条目不存在");
    const target = index + direction;
    if (target < 0 || target >= entries.length) return false;
    const from = entries[index], to = entries[target];
    if (!from || !to) throw new Error("播放条目不存在");
    [entries[index], entries[target]] = [to, from];
    return true;
  }

  function clearQueue(instance: Instance): void {
    try { cancel(instance); }
    finally {
      instance.desiredPlaying = false;
      instance.queue = [];
      instance.context = null;
      instance.current = null;
      instance.currentEntryId = null;
      instance.message = null;
      instance.shuffle = new ShuffleRound([], null, random);
      publish();
    }
  }

  playlists = sanitizePlaylists(options.initialPlaylists ?? []);
  if (options.initialInstance !== false) {
    const first = makeInstance();
    first.registered = true;
    instances = [first];
    activeInstanceId = first.id;
  }
  publish();

  const ready = options.persistence ? Promise.resolve().then(async () => {
    try {
      const loaded = sanitizePlaylists(await options.persistence!.load());
      if (disposed) return;
      const local = playlists.filter((playlist) => touchedBeforeHydrate.has(playlist.id));
      playlists = sanitizePlaylists([...local, ...loaded.filter((playlist) => !touchedBeforeHydrate.has(playlist.id))]);
    } catch (error) { persistenceFailure = new Error(`歌单加载失败：${message(error)}`); fail(persistenceFailure); }
    finally {
      hydrated = true;
      if (!disposed) {
        if (dirtyBeforeHydrate) persist([]);
        publish();
      }
    }
  }) : Promise.resolve();

  async function flush(): Promise<void> {
    await ready;
    await persistenceTail;
    // A retired runtime must remain reachable until late source/accept work has
    // handed its release responsibility back to this owner.
    if (disposed) await Promise.allSettled([...pendingActions]);
    let resourceFailure: unknown = null;
    try { await options.resources.flush?.(); } catch (error) { resourceFailure = error; }
    await Promise.all([...pendingReleases]);
    for (const lease of failedReleases) release(lease);
    await Promise.all([...pendingReleases]);
    if (failedReleases.size) throw new Error("部分媒体源尚未释放，请重试清理");
    if (resourceFailure) throw resourceFailure;
    if (persistenceFailure) throw persistenceFailure;
  }

  async function holdForExit(timeoutMs = 5_000): Promise<MultimediaExitHold> {
    if (disposed) throw new Error("多媒体模块已退出");
    if (exitHold) throw new Error("多媒体模块正在准备退出");
    if (!Number.isSafeInteger(timeoutMs) || timeoutMs < 1 || timeoutMs > 30_000) throw new Error("退出准备时间无效");
    const hold = { resume: new Map(instances.map(instance => [instance, instance.desiredPlaying])), released: false };
    exitHold = hold;
    const releaseHold = () => {
      if (hold.released || exitHold !== hold) return;
      hold.released = true;
      exitHold = null;
      for (const [instance, desired] of hold.resume) {
        if (disposed || instance.destroyed || !instances.includes(instance)) continue;
        instance.desiredPlaying = desired && (instance.loading || instance.current !== null);
        instance.intent += 1;
        if (instance.desiredPlaying && !instance.loading && instance.media.status !== "playing") {
          void asyncAction(instance.id, current => playLoaded(current, current.generation));
        }
      }
      hold.resume.clear();
      if (!disposed) publish();
    };
    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      for (const instance of instances) {
        instance.desiredPlaying = false; instance.intent += 1;
        if (instance.loading) void interruptCandidate(instance);
      }
      for (const instance of instances) pause(instance);
      publish();
      const settled = async () => {
        while (pendingActions.size > 0) {
          if (disposed || exitHold !== hold) throw new Error("多媒体退出准备已结束");
          await Promise.allSettled([...pendingActions]);
        }
        if (disposed || exitHold !== hold) throw new Error("多媒体退出准备已结束");
        await flush();
        if (disposed || exitHold !== hold) throw new Error("多媒体退出准备已结束");
      };
      await Promise.race([settled(), new Promise<never>((_, reject) => {
        timer = setTimeout(() => reject(new Error("多媒体退出准备超时，仍保留原会话")), timeoutMs);
      })]);
      return Object.freeze({ release: releaseHold });
    } catch (error) {
      releaseHold();
      throw error;
    } finally { if (timer !== undefined) clearTimeout(timer); }
  }

  return {
    ready,
    flush,
    holdForExit,
    isExitHeld: () => exitHold !== null,
    snapshot: () => cached,
    subscribe(listener) {
      if (disposed) return () => undefined;
      listeners.add(listener);
      return () => { listeners.delete(listener); };
    },
    subscribeTransport(listener) {
      if (disposed) return () => undefined;
      transportListeners.add(listener);
      return () => { transportListeners.delete(listener); };
    },
    createInstance: () => action<string | null>(() => {
      if (instances.length >= MAX_INSTANCES) throw new Error("最多同时保留 5 个多媒体实例");
      const instance = makeInstance();
      instance.registered = true;
      instances.push(instance);
      activeInstanceId = instance.id;
      publish();
      return instance.id;
    }, null),
    restoreInstance: (id) => action(() => {
      if (!/^[A-Za-z0-9._:-]{1,128}$/u.test(id)) throw new Error("多媒体实例标识无效");
      if (instances.some(instance => instance.id === id)) return true;
      if (instances.length >= MAX_INSTANCES) throw new Error("最多同时保留 5 个多媒体实例");
      const instance = makeInstance(id);
      instance.registered = true;
      instances.push(instance);
      if (!activeInstanceId) activeInstanceId = id;
      publish();
      return true;
    }, false),
    selectInstance: (id) => action(() => { activeInstanceId = requireInstance(id).id; publish(); }, undefined),
    destroyInstance: (id) => action(() => {
      const instance = requireInstance(id);
      cleanup(instance);
      instances = instances.filter((candidate) => candidate !== instance);
      if (activeInstanceId === id) activeInstanceId = instances[0]?.id ?? "";
      publish();
    }, undefined, id),
    setMode: (id, mode) => action(() => {
      if (!MODES.has(mode)) throw new Error("显示模式无效");
      requireInstance(id).mode = mode;
      publish();
    }, undefined, id),
    setNote: (id, value) => action(() => {
      const instance = requireInstance(id);
      if (typeof value !== "string") throw new Error("草稿内容格式无效");
      instance.note = instance.draft.replaceText(value);
      publish();
    }, undefined, id),
    playPlaylist: (id, playlistId, entryId) => asyncAction(id, async (instance) => {
      const playlist = requirePlaylist(playlistId);
      if (!playlist.entries.length) throw new Error("这个歌单还没有播放条目");
      if (entryId && !playlist.entries.some((entry) => entry.id === entryId)) throw new Error("播放条目不存在");
      controlled(instance);
      await replaceQueue(instance, playlist.entries.map(cloneEntry),
        { kind: "playlist", id: playlist.id, name: playlist.name }, entryId ?? playlist.entries[0]!.id);
    }),
    playQueueEntry: (id, entryId) => asyncAction(id, async (instance) => {
      const start = instance.queue.findIndex((entry) => entry.id === entryId);
      if (start < 0) throw new Error("播放队列条目不存在");
      controlled(instance);
      const round = new ShuffleRound(instance.queue.map(entry => entry.id), null, random);
      const ids = instance.repeat === "shuffle" ? [entryId, ...round.candidates(1).filter(id => id !== entryId)]
        : candidates(instance, start, 1, instance.repeat === "all");
      await open(instance, ids, true, { queue: instance.queue.map(cloneEntry), context: instance.context, round });
    }),
    playEntries: (id, entries, startId) => asyncAction(id, async (instance) => {
      const queue = sanitizeEntries(entries);
      if (!queue.length) throw new Error("没有可播放的预览条目");
      if (startId && !queue.some((entry) => entry.id === startId)) throw new Error("播放条目不存在");
      controlled(instance);
      await replaceQueue(instance, queue, { kind: "preview", id: `preview-${instance.id}`, name: "预览队列" }, startId ?? queue[0]!.id);
    }),
    playResourceQueue: (id, request) => {
      if (disposed) return Promise.reject(new Error("多媒体模块已退出"));
      if (exitHold) return Promise.reject(new Error(EXIT_HOLD_MESSAGE));
      return acceptedAction(async () => {
      const instance = requireInstance(id);
      const queue = sanitizeEntries(request.entries);
      if (!queue.length || queue.some((entry) => entry.ref.kind === "preview")) throw new Error("资源队列没有有效的正式引用");
      if (!request.context || !["folder", "resource"].includes(request.context.kind) ||
        !identifier(request.context.id) || !text(request.context.name, 300)) throw new Error("资源播放上下文无效");
      if (request.startEntryId && !queue.some((entry) => entry.id === request.startEntryId)) throw new Error("播放条目不存在");
      controlled(instance);
      const accepted = await replaceQueue(instance, queue,
        { kind: request.context.kind, id: request.context.id, name: text(request.context.name, 300) }, request.startEntryId ?? queue[0]!.id);
      if (!accepted) throw instance.openFailure ?? new Error(instance.message || "资源未能载入");
      });
    },
    togglePlay: (id) => asyncAction(id, async (instance) => {
      controlled(instance);
      if (instance.loading || instance.desiredPlaying || instance.media.status === "playing") {
        instance.desiredPlaying = !instance.desiredPlaying;
        instance.intent += 1;
        if (!instance.desiredPlaying) pause(instance);
        publish();
        return;
      }
      if (!instance.current || instance.media.status === "error" || !instance.lease) {
        if (!instance.queue.length) throw new Error("当前播放队列为空");
        const index = instance.queue.findIndex((entry) => entry.id === instance.currentEntryId);
        const start = Math.max(0, index);
        const ids = instance.repeat === "shuffle" ? [instance.queue[start]!.id,
          ...instance.shuffle.candidates(1).filter(id => id !== instance.queue[start]!.id)]
          : candidates(instance, start, 1, instance.repeat === "all");
        await open(instance, ids);
        return;
      }
      if (instance.media.status === "ended") instance.core.seek(0);
      instance.desiredPlaying = true;
      instance.intent += 1;
      const generation = instance.generation;
      await playLoaded(instance, generation);
    }),
    next: (id) => asyncAction(id, (instance) => { controlled(instance); return advance(instance, 1); }),
    previous: (id) => asyncAction(id, (instance) => { controlled(instance); return advance(instance, -1); }),
    seek: (id, seconds) => action(() => {
      if (!Number.isFinite(seconds)) throw new Error("播放时间无效");
      const instance = requireInstance(id);
      controlled(instance);
      if (instance.loading) {
        const recovery = interruptCandidate(instance);
        if (!instance.decoderIsAccepted) {
          const generation = instance.generation;
          void acceptedAction(async () => {
            await recovery;
            if (alive(instance, generation) && instance.decoderIsAccepted) instance.core.seek(Math.max(0, seconds));
          });
          return;
        }
      }
      instance.core.seek(Math.max(0, Math.min(seconds, instance.media.duration ?? Number.MAX_SAFE_INTEGER)));
    }, undefined, id),
    volume: (id, value) => action(() => {
      if (!Number.isFinite(value)) throw new Error("音量无效");
      requireInstance(id).core.setVolume(Math.max(0, Math.min(1, value)));
    }, undefined, id),
    mute: (id) => action(() => {
      const instance = requireInstance(id);
      instance.core.setMuted(!instance.media.muted);
    }, undefined, id),
    rate: (id, value) => action(() => {
      if (!Number.isFinite(value) || value < 0.5 || value > 2) throw new Error("播放速度应在 0.5 到 2 之间");
      requireInstance(id).core.setRate(value);
    }, undefined, id),
    pictureInPicture: (id) => asyncAction(id, async instance => {
      const port = instance.core.presentation;
      if (!port || instance.loading) throw new Error("当前媒体或宿主不支持画中画");
      if (port.snapshot().active) await port.exit();
      else await port.request();
    }),
    repeat: (id, mode) => action(() => {
      if (!REPEATS.has(mode)) throw new Error("循环模式无效");
      const instance = requireInstance(id);
      if (instance.repeat !== mode) instance.shuffle = new ShuffleRound(instance.queue.map(entry => entry.id),
        instance.current ? instance.currentEntryId : null, random);
      instance.repeat = mode;
      publish();
    }, undefined, id),
    attach: (id, target, visible, projectionId) => action(() => {
      const instance = requireInstance(id);
      if (target === null && projectionId !== undefined && instance.projectionId !== projectionId) return;
      instance.core.attach(target, visible);
      instance.projectionId = target === null ? null : projectionId ?? null;
    }, undefined, id, true),
    createPlaylist: (name) => action<string | null>(() => {
      if (playlists.length >= MAX_PLAYLISTS) throw new Error("歌单数量已达上限");
      const id = nextId("playlist", new Set(playlists.map((playlist) => playlist.id)));
      playlists.push({ id, name: validName(name), entries: [] });
      persist([id]);
      publish();
      return id;
    }, null),
    renamePlaylist: (id, name) => action(() => {
      requirePlaylist(id).name = validName(name);
      persist([id]);
      publish();
    }, undefined),
    deletePlaylist: (id) => action(() => {
      requirePlaylist(id);
      playlists = playlists.filter((playlist) => playlist.id !== id);
      persist([id]);
      publish();
    }, undefined),
    addToPlaylist: (id, entries) => action(() => {
      const playlist = requirePlaylist(id);
      const additions = sanitizeEntries(entries);
      if (!additions.length) throw new Error("没有可加入歌单的资源引用");
      const keys = new Set(playlist.entries.map((entry) => resourceKey(entry.ref)));
      const ids = new Set(playlist.entries.map((entry) => entry.id));
      let total = playlists.reduce((sum, item) => sum + item.entries.length, 0);
      let duplicate = false;
      let overflow = false;
      for (const entry of additions) {
        const key = resourceKey(entry.ref);
        if (keys.has(key)) { duplicate = true; continue; }
        if (playlist.entries.length >= MAX_ENTRIES || total >= MAX_TOTAL_ENTRIES) { overflow = true; break; }
        const entryId = nextId("entry", ids);
        ids.add(entryId);
        keys.add(key);
        playlist.entries.push({ ...entry, id: entryId });
        total += 1;
      }
      persist([id]);
      if (overflow) notice = "歌单条目已达上限：单歌单 1000 项，模块共 10000 项";
      else if (duplicate) notice = "该资源已在歌单中，未重复加入";
      publish();
    }, undefined),
    removeFromPlaylist: (id, entryId) => action(() => {
      const playlist = requirePlaylist(id);
      if (!playlist.entries.some((entry) => entry.id === entryId)) throw new Error("播放条目不存在");
      playlist.entries = playlist.entries.filter((entry) => entry.id !== entryId);
      persist([id]);
      publish();
    }, undefined),
    movePlaylistEntry: (id, entryId, direction) => action(() => {
      const playlist = requirePlaylist(id);
      if (move(playlist.entries, entryId, direction)) { persist([id]); publish(); }
    }, undefined),
    moveQueueEntry: (id, entryId, direction) => action(() => {
      const instance = requireInstance(id);
      if (instance.loading) interruptCandidate(instance);
      if (move(instance.queue, entryId, direction)) publish();
    }, undefined, id),
    removeQueueEntry: (id, entryId) => action(() => {
      const instance = requireInstance(id);
      const index = instance.queue.findIndex((entry) => entry.id === entryId);
      if (index < 0) throw new Error("播放条目不存在");
      if (instance.loading) interruptCandidate(instance);
      instance.queue.splice(index, 1);
      instance.shuffle.remove(entryId);
      if (instance.currentEntryId !== entryId) { publish(); return; }
      const autoplay = instance.desiredPlaying;
      if (!instance.queue.length) {
        clearQueue(instance);
        return;
      }
      const start = Math.min(index, instance.queue.length - 1);
      void asyncAction(id, (current) => open(current, current.repeat === "shuffle"
        ? [current.queue[start]!.id, ...current.shuffle.candidates(1).filter(id => id !== current.queue[start]!.id)]
        : candidates(current, start, 1, current.repeat === "all"), autoplay).then(() => undefined));
    }, undefined, id),
    clearQueue: (id) => action(() => clearQueue(requireInstance(id)), undefined, id),
    saveQueueAsPlaylist: (instanceId, name) => action<string | null>(() => {
      const instance = requireInstance(instanceId);
      if (!instance.queue.length) throw new Error("当前播放队列为空");
      if (instance.queue.some(entry => entry.ref.kind === "preview")) throw new Error("临时文件不能保存为歌单，请先通过资源管理器引入");
      const title = validName(name);
      const entries = sanitizeEntries(instance.queue, MAX_ENTRIES, true);
      if (playlists.length >= MAX_PLAYLISTS || playlists.reduce((total, playlist) => total + playlist.entries.length, 0) + entries.length > MAX_TOTAL_ENTRIES) {
        throw new Error("歌单数量或条目已达上限，未创建新歌单");
      }
      const id = nextId("playlist", new Set(playlists.map(playlist => playlist.id)));
      const ids = new Set<string>();
      const saved = entries.map(entry => {
        const entryId = nextId("entry", ids); ids.add(entryId);
        return { ...entry, id: entryId };
      });
      playlists.push({ id, name: title, entries: saved });
      persist([id]);
      publish();
      return id;
    }, null, instanceId),
    reserve: () => action(() => { notice = RESERVED_MESSAGE; publish(); }, undefined),
    notify: (value) => action(() => { notice = text(value, 1000) || "操作未能完成，请重试"; publish(); }, undefined, undefined, true),
    dismissNotice: () => action(() => { notice = null; publish(); }, undefined),
    dispose() {
      if (disposed) return;
      disposed = true;
      if (exitHold) { exitHold.resume.clear(); exitHold.released = true; exitHold = null; }
      instances.forEach(cleanup);
      publish();
      listeners.clear();
      transportListeners.clear();
    },
  };
}
