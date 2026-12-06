import type { MediaPort, ModuleSnapshot } from "../contracts.js";
import { resourceKey } from "../contracts.js";
import { createMultimediaMediaPort, type MultimediaMediaPortOptions } from "../../../tools/media-player/persistent-media-player.js";
import { createTimedTrackTimeline, type TimedTrack, type TimedTrackKind, type TimedTrackTimeline } from "../../../tools/timed-text/timed-track-timeline.js";
import type { TimedTextDocument } from "../../../tools/timed-text/timed-text.js";
import { createMultimediaOverlay, type MultimediaOverlay } from "../../../tools/video-tool/timed-text-presentation.js";
import { VIDEO_OVERLAY_DEFAULT_SETTINGS, normalizeVideoOverlaySettings, type VideoOverlaySettings } from "../../../tools/video-tool/video-overlay.js";

export interface TimedTrackView { id: string; kind: TimedTrackKind; name: string; enabled: boolean; offsetMs: number; cueCount: number; }
export interface PresentationSnapshot {
  tracks: Readonly<Record<string, ReadonlyArray<TimedTrackView>>>;
  settings: Readonly<Record<string, VideoOverlaySettings>>;
  lyrics: Readonly<Record<string, { readonly resource: string | null; readonly tracks: ReadonlyArray<TimedTrack> }>>;
}
interface Owner {
  media: MediaPort; timeline: TimedTrackTimeline; overlay: MultimediaOverlay;
  resource: string | null; tracksVisible: boolean; names: Map<string, string>;
  settings: VideoOverlaySettings; unsubscribe: () => void;
}

export function createPresentationTools(options: {
  mediaOptions?: MultimediaMediaPortOptions | undefined;
  createMedia?: ((instanceId: string) => MediaPort) | undefined;
  isWriteBlocked?: () => boolean;
  onWriteBlocked?: () => void;
} = {}) {
  const owners = new Map<string, Owner>();
  const listeners = new Set<() => void>();
  let cached: PresentationSnapshot = Object.freeze({ tracks: Object.freeze({}), settings: Object.freeze({}), lyrics: Object.freeze({}) });
  function publish() {
    const tracks: Record<string, ReadonlyArray<TimedTrackView>> = {};
    const settings: Record<string, VideoOverlaySettings> = {};
    const lyrics: Record<string, { readonly resource: string | null; readonly tracks: ReadonlyArray<TimedTrack> }> = {};
    for (const [id, owner] of owners) {
      tracks[id] = Object.freeze(owner.timeline.snapshot().map(track => Object.freeze({
        id: track.id, kind: track.kind, name: owner.names.get(track.id) ?? track.id,
        enabled: track.enabled, offsetMs: track.offsetMs, cueCount: track.document.cues.length,
      })));
      settings[id] = owner.settings;
      lyrics[id] = Object.freeze({ resource: owner.resource,
        tracks: Object.freeze(owner.timeline.snapshot().filter(track => track.kind === "lyric")) });
    }
    cached = Object.freeze({ tracks: Object.freeze(tracks), settings: Object.freeze(settings), lyrics: Object.freeze(lyrics) });
    for (const listener of listeners) { try { listener(); } catch { /* Isolate view subscriptions. */ } }
  }
  function requireOwner(instanceId: string): Owner {
    const owner = owners.get(instanceId);
    if (!owner) throw new Error("多媒体实例不存在");
    return owner;
  }
  function canWrite(): boolean {
    if (!options.isWriteBlocked?.()) return true;
    try { options.onWriteBlocked?.(); } catch { /* Display feedback cannot invalidate an accepted source. */ }
    return false;
  }
  function trackOwner(instanceId: string, expectedResource: string): Owner {
    const owner = requireOwner(instanceId);
    if (typeof expectedResource !== "string" || !expectedResource || owner.resource !== expectedResource) {
      throw new Error("播放资源已切换，未载入这份时间文本");
    }
    return owner;
  }
  function trackName(name: string): string {
    if (typeof name !== "string" || !name.trim() || /[\u0000-\u001f\u007f]/u.test(name)) throw new Error("时间文本名称无效");
    return name.trim().slice(0, 256);
  }
  function importTrackBytes(instanceId: string, bytes: Uint8Array, sourceName: string, kind: TimedTrackKind,
    expectedResource: string, trackId = `user-${kind}`) {
    if (!canWrite()) return false;
    if (bytes.byteLength <= 0 || bytes.byteLength > 1_048_576) throw new Error("时间文本文件需在 1 MiB 内且不能为空");
    const owner = trackOwner(instanceId, expectedResource);
    const name = trackName(sourceName);
    // Parsing validates the complete new document before replacing the accepted track.
    owner.timeline.parseTrack({ id: trackId, kind, bytes, sourceName: name, enabled: true });
    owner.names.set(trackId, name);
    owner.tracksVisible = true;
    publish();
    return true;
  }
  return {
    snapshot: () => cached,
    subscribe(listener: () => void) { listeners.add(listener); return () => { listeners.delete(listener); }; },
    create(instanceId: string): MediaPort {
      if (!canWrite()) throw new Error("正在准备退出，暂不创建播放器");
      if (owners.has(instanceId)) throw new Error("每个多媒体实例只能拥有一个播放器");
      const media = options.createMedia?.(instanceId) ?? createMultimediaMediaPort(options.mediaOptions);
      const timeline = createTimedTrackTimeline();
      const overlayTimeline: TimedTrackTimeline = {
        ...timeline,
        presentationCues: () => timeline.presentationCues(media.snapshot().picture === "absent" ? ["subtitle", "danmaku"] : undefined),
        subscribe(listener) {
          let picture = media.snapshot().picture;
          const text = timeline.subscribe(listener);
          const state = media.subscribe(snapshot => {
            if (snapshot.picture !== picture) { picture = snapshot.picture; listener(); }
          });
          return () => { text(); state(); };
        },
      };
      let overlay: MultimediaOverlay;
      try { overlay = createMultimediaOverlay(media, overlayTimeline,
        options.mediaOptions?.document ? { document: options.mediaOptions.document } : {}); }
      catch (error) { timeline.dispose(); media.dispose(); throw error; }
      const owner: Owner = { media, timeline, overlay, resource: null, tracksVisible: true,
        names: new Map(), settings: VIDEO_OVERLAY_DEFAULT_SETTINGS, unsubscribe: () => undefined };
      owners.set(instanceId, owner);
      owner.unsubscribe = timeline.subscribe(publish);
      publish();
      return {
        ...(media.presentation ? { presentation: media.presentation } : {}),
        load: (source, loadOptions) => media.load(source, loadOptions), play: () => media.play(), pause: () => media.pause(), seek: value => media.seek(value),
        setVolume: value => media.setVolume(value), setMuted: value => media.setMuted(value), setRate: value => media.setRate(value),
        snapshot: () => media.snapshot(), subscribe: listener => media.subscribe(listener),
        attach(target, visible) { media.attach(target, visible); overlay.attach(target, visible); },
        dispose() { owner.unsubscribe(); overlay.dispose(); timeline.dispose(); media.dispose(); owners.delete(instanceId); publish(); },
      };
    },
    reconcile(snapshot: ModuleSnapshot) {
      for (const instance of snapshot.instances) {
        const owner = owners.get(instance.id);
        if (!owner) continue;
        const next = instance.current ? `${resourceKey(instance.current.ref)}:${instance.current.revision}` : null;
        if (next === owner.resource) continue;
        const hadTracks = owner.timeline.snapshot().length > 0;
        owner.resource = next;
        owner.timeline.clear();
        owner.names.clear();
        owner.tracksVisible = true;
        if (!hadTracks) publish();
      }
    },
    resourceKey(instanceId: string) { return owners.get(instanceId)?.resource ?? null; },
    lyricFrame(instanceId: string, expectedResource: string, positionMs: number) {
      const owner = owners.get(instanceId);
      if (!owner || owner.resource !== expectedResource || !Number.isFinite(positionMs) || positionMs < 0) return [];
      return owner.timeline.at(positionMs).lyrics;
    },
    async importTrack(instanceId: string, file: File, kind: TimedTrackKind, expectedResource: string) {
      if (!canWrite()) return false;
      if (file.size <= 0 || file.size > 1_048_576) throw new Error("时间文本文件需在 1 MiB 内且不能为空");
      const bytes = new Uint8Array(await file.arrayBuffer());
      return importTrackBytes(instanceId, bytes, file.name, kind, expectedResource);
    },
    importTrackBytes,
    importProvidedTrack(instanceId: string, trackId: string, name: string, kind: TimedTrackKind,
      document: TimedTextDocument, expectedResource: string) {
      if (!canWrite()) return false;
      const owner = trackOwner(instanceId, expectedResource);
      const acceptedName = trackName(name);
      owner.timeline.setTrack({ id: trackId, kind, document, enabled: true });
      owner.names.set(trackId, acceptedName);
      owner.tracksVisible = true;
      publish();
      return true;
    },
    setTrackOffset(instanceId: string, trackId: string, offsetMs: number) { if (canWrite()) requireOwner(instanceId).timeline.setOffset(trackId, offsetMs); },
    setTrackEnabled(instanceId: string, trackId: string, enabled: boolean) { if (canWrite()) requireOwner(instanceId).timeline.setEnabled(trackId, enabled); },
    removeTrack(instanceId: string, trackId: string) {
      if (!canWrite()) return;
      const owner = requireOwner(instanceId); owner.names.delete(trackId); owner.timeline.removeTrack(trackId);
    },
    setOverlaySettings(instanceId: string, settings: VideoOverlaySettings) {
      if (!canWrite()) return;
      const owner = requireOwner(instanceId);
      owner.settings = normalizeVideoOverlaySettings(settings);
      owner.overlay.setSettings(owner.settings);
      publish();
    },
    toggleKind(instanceId: string, kind: TimedTrackKind): boolean | null {
      if (!canWrite()) return null;
      const owner = requireOwner(instanceId);
      const tracks = owner.timeline.snapshot().filter(track => track.kind === kind);
      if (!tracks.length) return null;
      const enabled = !tracks.some(track => track.enabled);
      for (const track of tracks) owner.timeline.setEnabled(track.id, enabled);
      return enabled;
    },
    toggleTracks(instanceId: string): boolean | null {
      if (!canWrite()) return null;
      const owner = owners.get(instanceId);
      if (!owner || owner.timeline.snapshot().length === 0) return null;
      owner.tracksVisible = !owner.tracksVisible;
      for (const track of owner.timeline.snapshot()) owner.timeline.setEnabled(track.id, owner.tracksVisible);
      return owner.tracksVisible;
    },
  };
}
