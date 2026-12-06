interface SystemMediaInstance {
  id: string;
  current: { title: string; subtitle?: string | undefined; cover?: string | undefined } | null;
  loading: boolean;
  desiredPlaying?: boolean;
  media: { status: string; duration: number | null; currentTime: number; rate: number };
}
export interface SystemMediaModule {
  snapshot(): { instances: ReadonlyArray<SystemMediaInstance> };
  subscribe(listener: () => void): () => void;
  subscribeTransport?(listener: (instanceId: string) => void): () => void;
  togglePlay(id: string): Promise<void>;
  seek(id: string, seconds: number): void;
  next(id: string): Promise<void>;
  previous(id: string): Promise<void>;
}

/** One Document-wide owner. Rendering and automatic advancement never claim it. */
export function createMediaSessionController(options: {
  module: SystemMediaModule;
  session?: MediaSession | null | undefined;
  createMetadata?: ((data: MediaMetadataInit) => MediaMetadata) | undefined;
  isCurrent?: (() => boolean) | undefined;
}) {
  const session = options.session === undefined ? globalThis.navigator?.mediaSession : options.session;
  const createMetadata = options.createMetadata ?? (data => new MediaMetadata(data));
  const order = new Map<string, number>(), accepted = new Map<string, SystemMediaInstance>();
  let ordinal = 0, ownerId: string | null = null, disposed = false, dispatching = false;
  let available = Boolean(session), metadataKey = "";
  let handlersActive = false;
  const actions: MediaSessionAction[] = ["play", "pause", "seekto", "seekbackward", "seekforward", "previoustrack", "nexttrack"];
  const live = () => !disposed && (options.isCurrent?.() ?? true);
  const valid = (instance: SystemMediaInstance | undefined): instance is SystemMediaInstance =>
    Boolean(instance?.current && !["error", "disposed", "idle"].includes(instance.media.status));
  const clear = () => {
    if (!session) return;
    setHandlers(false);
    metadataKey = "";
    try { session.metadata = null; session.playbackState = "none"; session.setPositionState?.(); } catch { /* Optional OS presentation only. */ }
  };
  function update() {
    if (!session || !available || !live()) return;
    const instances = options.module.snapshot().instances;
    for (const id of order.keys()) if (!instances.some(instance => instance.id === id)) { order.delete(id); accepted.delete(id); }
    for (const instance of instances) if (!instance.loading) accepted.set(instance.id, { ...instance,
      current: instance.current ? { ...instance.current } : null, media: { ...instance.media } });
    const selected = instances.find(instance => instance.id === ownerId);
    if (!selected || (!selected.loading && !valid(selected))) {
      ownerId = [...order].sort((a, b) => b[1] - a[1]).find(([id]) => {
        const instance = accepted.get(id); return valid(instance) && instance.media.status === "playing";
      })?.[0] ?? null;
    }
    const current = ownerId === null ? undefined : accepted.get(ownerId);
    if (!valid(current)) { clear(); return; }
    if (!setHandlers(true)) return;
    const source = current.current!;
    const key = JSON.stringify([ownerId, source.title, source.subtitle, source.cover]);
    try {
      if (key !== metadataKey) {
        // Only host-controlled cover references may be exposed to the OS.
        const artwork = source.cover && /^(?:http:\/\/yichen-[a-z-]+\.localhost|yichen-[a-z-]+:\/\/localhost)\//u.test(source.cover)
          ? [{ src: source.cover }] : [];
        session.metadata = createMetadata({ title: source.title, artist: source.subtitle ?? "", artwork });
        metadataKey = key;
      }
      session.playbackState = current.media.status === "playing" ? "playing" : "paused";
      const { duration, currentTime, rate } = current.media;
      if (duration !== null && Number.isFinite(duration) && duration > 0 && Number.isFinite(currentTime) &&
        Number.isFinite(rate) && rate > 0) session.setPositionState?.({ duration, position: Math.max(0, Math.min(duration, currentTime)), playbackRate: rate });
      else session.setPositionState?.();
    } catch { /* An OS metadata failure never interrupts the media owner. */ }
  }
  function dispatch(action: MediaSessionAction, details: MediaSessionActionDetails) {
    if (!live() || ownerId === null) return;
    const instance = options.module.snapshot().instances.find(instance => instance.id === ownerId);
    if (!valid(instance) || instance.loading) return;
    const id = instance.id;
    dispatching = true;
    try {
      let result: void | Promise<void>;
      if (action === "play" || action === "pause") {
        if ((instance.desiredPlaying ?? instance.media.status === "playing") === (action === "play")) return;
        result = options.module.togglePlay(id);
      } else if (action === "nexttrack") result = options.module.next(id);
      else if (action === "previoustrack") result = options.module.previous(id);
      else {
        const offset = details.seekOffset === undefined ? 10 : details.seekOffset;
        const seconds = action === "seekto" ? details.seekTime : instance.media.currentTime + (action === "seekbackward" ? -offset : offset);
        if (seconds === undefined || !Number.isFinite(seconds) || !Number.isFinite(offset) || offset < 0) return;
        result = options.module.seek(id, Math.max(0, seconds));
      }
      void Promise.resolve(result).catch(() => undefined);
    } finally { dispatching = false; }
  }
  const callbacks = new Map(actions.map(action => [action, (details: MediaSessionActionDetails) => dispatch(action, details)]));
  function setHandlers(enabled: boolean): boolean {
    if (!session || handlersActive === enabled) return available;
    handlersActive = enabled;
    try { for (const action of actions) session.setActionHandler(action, enabled ? callbacks.get(action)! : null); }
    catch {
      available = false; handlersActive = false;
      for (const action of actions) { try { session.setActionHandler(action, null); } catch { /* Unsupported action. */ } }
      clear();
    }
    return available;
  }
  const unsubscribeTransport = options.module.subscribeTransport?.(id => {
    if (!live() || dispatching) return;
    order.set(id, ++ordinal); ownerId = id;
  });
  const unsubscribe = options.module.subscribe(update);
  update();
  return Object.freeze({
    snapshot: () => Object.freeze({ available: available && live(), ownerId: live() ? ownerId : null }),
    dispose() {
      if (disposed) return;
      disposed = true; unsubscribe(); unsubscribeTransport?.();
      clear(); order.clear(); accepted.clear(); ownerId = null;
    },
  });
}
