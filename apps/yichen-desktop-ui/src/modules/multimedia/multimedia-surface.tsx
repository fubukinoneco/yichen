import { useMemo, useRef, useSyncExternalStore } from "react";
import type { DisplayMode, ResourceRef } from "./contracts.js";
import type { TimedTrackKind } from "../../tools/timed-text/timed-track-timeline.js";
import type { MultimediaRuntime } from "./runtime.js";
import type { ResourceCatalogView } from "./ui/types.js";
import { App } from "./ui/app.js";
import { activeLyricIds, lyricLines } from "./adapters/lyric-presentation.js";

const EMPTY_LYRIC_TRACKS = Object.freeze([]);

export interface MultimediaSurfaceProps {
  runtime: MultimediaRuntime;
  instanceId?: string | undefined;
  displayMode?: DisplayMode | undefined;
  showModuleRail?: boolean | undefined;
  onDisplayModeChange?: ((mode: DisplayMode) => void | Promise<void>) | undefined;
  catalog?: ResourceCatalogView;
  onUseResource?: (ref: ResourceRef, instanceId: string) => void | Promise<void>;
}

export function MultimediaSurface({ runtime, catalog, onUseResource, instanceId: boundInstanceId, displayMode,
  showModuleRail, onDisplayModeChange }: MultimediaSurfaceProps) {
  const container = useRef<HTMLDivElement>(null);
  const fileInput = useRef<HTMLInputElement>(null);
  const pending = useRef<{ instanceId: string; kind: TimedTrackKind; resource: string } | null>(null);
  const moduleSnapshot = useSyncExternalStore(runtime.module.subscribe, runtime.module.snapshot);
  const presentation = useSyncExternalStore(runtime.presentation.subscribe, runtime.presentation.snapshot);
  const instanceId = boundInstanceId ?? moduleSnapshot.activeInstanceId;
  const lyricSource = presentation.lyrics[instanceId];
  const lyricTracks = lyricSource?.tracks ?? EMPTY_LYRIC_TRACKS;
  const lines = useMemo(() => lyricLines(lyricTracks), [lyricTracks]);
  const instance = moduleSnapshot.instances.find(item => item.id === instanceId);
  const lyricResource = lyricSource?.resource;
  const showLyrics = instance?.media.picture === "absent" && (displayMode ?? instance.mode) !== "audio" && lines.length > 0;
  const lyrics = lyricResource ? { resource: lyricResource, lines,
    activeIds: showLyrics ? activeLyricIds(runtime.presentation.lyricFrame(instanceId, lyricResource,
      (instance?.media.currentTime ?? 0) * 1000)) : [] } : undefined;
  const chooseTrack = (kind: TimedTrackKind) => {
    const resource = runtime.presentation.resourceKey(instanceId);
    if (!resource) { runtime.module.notify("请先选择播放资源"); return; }
    pending.current = { instanceId, kind, resource };
    if (fileInput.current) {
      fileInput.current.accept = { subtitle: ".srt,.vtt,.ass,.ssa", lyric: ".lrc,.srt,.vtt", danmaku: ".ass,.ssa,.xml,.json" }[kind];
      fileInput.current.value = "";
      fileInput.current.click();
    }
  };
  const toggleKind = (kind: TimedTrackKind) => {
    if (runtime.presentation.toggleKind(instanceId, kind) === null) chooseTrack(kind);
  };
  return <div ref={container} className="multimedia-module-surface">
    <input ref={fileInput} type="file" hidden aria-label="选择时间文本文件" onChange={event => {
      const file = event.target.files?.[0];
      const request = pending.current;
      pending.current = null;
      if (!file || !request) return;
      void runtime.presentation.importTrack(request.instanceId, file, request.kind, request.resource)
        .catch(error => runtime.module.notify(error instanceof Error ? error.message : "时间文本未能载入"));
    }} />
    <App module={runtime.module} instanceId={boundInstanceId} displayMode={displayMode} showModuleRail={showModuleRail}
      resourceDetails={runtime.details}
      onDisplayModeChange={onDisplayModeChange} catalog={catalog} onUseResource={onUseResource}
      tracks={presentation.tracks[instanceId] ?? []} overlaySettings={presentation.settings[instanceId]}
      lyrics={lyrics} onSeekLyric={(line, expectedResource) => {
        if (runtime.presentation.resourceKey(instanceId) !== expectedResource) return;
        const current = runtime.presentation.snapshot().lyrics[instanceId];
        const track = current?.tracks.find(item => item.id === line.trackId && item.enabled);
        const cue = track?.document.cues.find(item => item.id === line.cueId && item.text.trim());
        if (!track || !cue) return;
        const position = cue.start_ms + track.offsetMs;
        if (Number.isFinite(position)) runtime.module.seek(instanceId, Math.max(0, position) / 1000);
      }}
      onImportTrack={chooseTrack} onToggleTracks={() => {
        if (runtime.presentation.toggleTracks(instanceId) === null) chooseTrack("subtitle");
      }}
      onToggleSubtitles={() => toggleKind("subtitle")} onToggleDanmaku={() => toggleKind("danmaku")}
      onTrackEnabled={(id, enabled) => runtime.presentation.setTrackEnabled(instanceId, id, enabled)}
      onTrackOffset={(id, offset) => runtime.presentation.setTrackOffset(instanceId, id, offset)}
      onRemoveTrack={id => runtime.presentation.removeTrack(instanceId, id)}
      onOverlaySettings={settings => runtime.presentation.setOverlaySettings(instanceId, settings)}
      onFullscreen={async () => {
        const stage = container.current?.querySelector<HTMLElement>(".mm-stage");
        if (!stage || typeof stage.requestFullscreen !== "function") throw new Error("当前宿主不支持全屏媒体投影");
        await stage.requestFullscreen();
      }} />
  </div>;
}
