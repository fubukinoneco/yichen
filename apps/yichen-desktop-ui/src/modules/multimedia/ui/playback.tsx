import { useLayoutEffect, useRef } from "react";
import {
  Captions, ChevronRight, FolderOpen, ListMusic, LoaderCircle, Maximize, MessagesSquare,
  Info, Music2, Pause, PictureInPicture2, Play, Repeat, Repeat1, RotateCcw, RotateCw, Shuffle,
  SkipBack, SkipForward, Volume2, VolumeX, type LucideIcon,
} from "lucide-react";
import type { InstanceSnapshot, ModulePort, RepeatMode } from "../contracts.js";
import { formatTime, IconButton, statusLabel } from "./common.js";
import type { AppProps, Perform } from "./types.js";
import { LyricScroller } from "./lyrics.js";

const REPEATS: { id: RepeatMode; label: string; Icon: LucideIcon }[] = [
  { id: "sequence", label: "顺序播放", Icon: ListMusic },
  { id: "all", label: "列表循环", Icon: Repeat },
  { id: "one", label: "单曲循环", Icon: Repeat1 },
  { id: "shuffle", label: "随机播放", Icon: Shuffle },
];

export function MediaStage({ instance, module, perform, visible, onChoosePreview, chooseLabel = "资源目录", lyrics, onSeekLyric }: {
  instance: InstanceSnapshot; module: ModulePort; perform: Perform;
  visible: boolean; onChoosePreview: () => void;
  chooseLabel?: string;
  lyrics?: AppProps["lyrics"];
  onSeekLyric?: AppProps["onSeekLyric"];
}) {
  const mount = useRef<HTMLDivElement>(null);
  const projectionId = useRef(`multimedia-view-${globalThis.crypto.randomUUID()}`);
  useLayoutEffect(() => {
    perform(() => module.attach(instance.id, visible ? mount.current : null, visible, projectionId.current));
  }, [instance.id, module, visible, perform]);
  useLayoutEffect(() => () => {
    perform(() => module.attach(instance.id, null, false, projectionId.current));
  }, [instance.id, module, perform]);
  const playing = instance.media.status === "playing";
  const pictureAbsent = instance.media.picture === "absent";
  const scrollingLyrics = !instance.switchingSource && pictureAbsent && lyrics && lyrics.lines.length > 0;
  return <div className={`mm-stage ${playing ? "is-playing" : ""} ${pictureAbsent ? "is-audio-source" : ""} ${scrollingLyrics ? "has-scrolling-lyrics" : ""} ${!instance.current ? "is-empty" : ""}`}
    aria-label="媒体画面" hidden={!visible} data-picture={instance.media.picture} data-source-switching={instance.switchingSource ?? false}>
    <div ref={mount} className="mm-media-mount" data-testid="media-mount" />
    {(!instance.current || pictureAbsent) && <div className="mm-stage-art">
      {instance.current?.cover ? <img src={instance.current.cover} alt="当前资源封面" /> : <Music2 aria-hidden="true" />}
      {!instance.current && <><strong>未选择资源</strong>
        <button type="button" onClick={onChoosePreview}>{chooseLabel}<ChevronRight aria-hidden="true" /></button></>}
    </div>}
    {scrollingLyrics && <LyricScroller key={lyrics.resource} lyrics={lyrics} visible={visible} onSeek={onSeekLyric} />}
    {instance.current && !instance.loading && <button type="button" className="mm-stage-play"
      aria-label={playing ? "暂停画面播放" : "播放画面"} title={playing ? "暂停" : "播放"}
      onClick={() => perform(() => module.togglePlay(instance.id))}>
      {playing ? <Pause aria-hidden="true" /> : <Play aria-hidden="true" />}
    </button>}
    {instance.loading && <span className="mm-stage-loading"><LoaderCircle aria-hidden="true" /><span>加载中</span></span>}
    {(instance.message || instance.media.error) && <span className="mm-stage-status" role="status">
      {instance.message || instance.media.error}</span>}
  </div>;
}

export function Transport({ instance, module, perform, compact, onImportTrack, onToggleTracks,
  onToggleSubtitles, onToggleDanmaku, onFullscreen, onBrowseResources, onShowDetails }: {
  instance: InstanceSnapshot; module: ModulePort; perform: Perform; compact: boolean;
  onImportTrack?: AppProps["onImportTrack"]; onToggleTracks?: AppProps["onToggleTracks"];
  onToggleSubtitles?: AppProps["onToggleSubtitles"]; onToggleDanmaku?: AppProps["onToggleDanmaku"];
  onFullscreen?: AppProps["onFullscreen"];
  onBrowseResources?: () => void;
  onShowDetails?: () => void;
}) {
  const repeatIndex = Math.max(0, REPEATS.findIndex((repeat) => repeat.id === instance.repeat));
  const repeat = REPEATS[repeatIndex]!;
  const duration = instance.media.duration;
  const canSeek = !instance.loading && instance.current !== null && duration !== null && Number.isFinite(duration) && duration > 0;
  const playing = instance.media.status === "playing";
  return <div className={`mm-transport ${compact ? "is-compact" : ""}`} aria-label="播放控制">
    <div className="mm-seek-row"><output>{formatTime(instance.current ? instance.media.currentTime : 0)}</output>
      <input type="range" aria-label="播放进度" min={0} max={canSeek ? duration : 1} step={0.05}
        disabled={!canSeek} value={canSeek ? Math.min(instance.media.currentTime, duration) : 0}
        onChange={(event) => perform(() => module.seek(instance.id, Number(event.target.value)))} />
      <output>{formatTime(instance.current ? duration : null)}</output></div>
    <div className="mm-transport-row">
      <span className="mm-playback-status" title={instance.current?.title}>
        <span>{statusLabel(instance)}</span>{compact && instance.current && <strong>{instance.current.title}</strong>}
      </span>
      <div className="mm-transport-buttons">
        <IconButton icon={repeat.Icon} label={`播放模式：${repeat.label}`} active={instance.repeat !== "sequence"}
          onClick={() => perform(() => module.repeat(instance.id, REPEATS[(repeatIndex + 1) % REPEATS.length]!.id))} />
        <IconButton icon={SkipBack} label="上一项" disabled={!instance.queue.length}
          onClick={() => perform(() => module.previous(instance.id))} />
        <IconButton icon={RotateCcw} label="后退 10 秒" disabled={!canSeek} className="mm-seek-step"
          onClick={() => perform(() => module.seek(instance.id, Math.max(0, instance.media.currentTime - 10)))} />
        <button type="button" className="mm-play-button" title={playing ? "暂停" : "播放"}
          aria-label={playing ? "暂停" : "播放"} disabled={!instance.current && !instance.queue.length}
          onClick={() => perform(() => module.togglePlay(instance.id))}>
          {playing ? <Pause aria-hidden="true" /> : <Play aria-hidden="true" />}</button>
        <IconButton icon={RotateCw} label="前进 10 秒" disabled={!canSeek} className="mm-seek-step"
          onClick={() => perform(() => module.seek(instance.id, instance.media.currentTime + 10))} />
        <IconButton icon={SkipForward} label="下一项" disabled={!instance.queue.length}
          onClick={() => perform(() => module.next(instance.id))} />
      </div>
      <div className="mm-player-utilities">
        {compact && onBrowseResources && <IconButton icon={FolderOpen} label="资源目录" onClick={onBrowseResources} />}
        {compact && <IconButton icon={Info} label="更多资源信息" onClick={() => perform(() => onShowDetails ? onShowDetails() : module.reserve())} />}
        <IconButton icon={instance.media.muted ? VolumeX : Volume2} label={instance.media.muted ? "取消静音" : "静音"}
          onClick={() => perform(() => module.mute(instance.id))} />
        <input type="range" aria-label="音量" min={0} max={1} step={0.01} value={instance.media.volume}
          onChange={(event) => perform(() => module.volume(instance.id, Number(event.target.value)))} />
        <select aria-label="播放速度" title="播放速度" value={instance.media.rate}
          onChange={(event) => perform(() => module.rate(instance.id, Number(event.target.value)))}>
          {[0.5, 0.75, 1, 1.25, 1.5, 2].map((rate) => <option key={rate} value={rate}>{rate}x</option>)}
        </select>
        <IconButton icon={PictureInPicture2} label={instance.media.pictureInPicture?.active ? "退出画中画" : "画中画"}
          active={instance.media.pictureInPicture?.active ?? false} disabled={instance.loading || !module.pictureInPicture || !instance.media.pictureInPicture?.eligible}
          onClick={() => perform(() => module.pictureInPicture?.(instance.id))} />
        {!compact && <><span className="mm-divider" />
          <IconButton icon={Captions} label="字幕" onClick={() => perform(() => onToggleSubtitles ? onToggleSubtitles() : onToggleTracks ? onToggleTracks() : module.reserve())} />
          <IconButton icon={MessagesSquare} label="弹幕" onClick={() => perform(() => onToggleDanmaku ? onToggleDanmaku() : onImportTrack ? onImportTrack("danmaku") : module.reserve())} />
          <IconButton icon={Maximize} label="全屏播放器" onClick={() => perform(() => onFullscreen ? onFullscreen() : module.reserve())} />
        </>}
      </div>
    </div>
  </div>;
}
