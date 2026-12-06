import { useId, useState } from "react";
import {
  ArrowDown, ArrowUp, Captions, Check, Clock3, FileAudio, FolderOpen, Info,
  ListMusic, ListPlus, ListX, MessageCircle, MessagesSquare, Monitor, Music2, NotebookPen,
  Pencil, Play, Plus, RefreshCw, RotateCcw, Settings2, Trash2, X,
} from "lucide-react";
import type { InstanceSnapshot, ModulePort, ModuleSnapshot, PlaylistEntry } from "../contracts.js";
import { Command, Empty, formatTime, IconButton, TabBar } from "./common.js";
import { MediaEntryRow, PlaylistNameForm } from "./library.js";
import type { AppProps, ControlTab, Perform } from "./types.js";
import type { MultimediaResourceDetailsPort } from "../resource-details.js";
import { formatResourceUpdatedAt, useResourceDetails } from "./use-resource-details.js";

export function NoteEditor({ instance, value, onChange, variant = "page" }: {
  instance: InstanceSnapshot; value: string; onChange: (text: string) => void;
  variant?: "page" | "compact" | "study";
}) {
  return <section className={`mm-note-editor mm-note-${variant}`} aria-label="日志草稿">
    <header><span><NotebookPen aria-hidden="true" />日志</span>
      <span className="mm-draft-label">会话草稿</span>
      <span className="mm-note-time"><Clock3 aria-hidden="true" />{formatTime(instance.media.currentTime)}</span>
    </header>
    <textarea aria-label="日志内容" placeholder="此刻的想法" rows={variant === "compact" ? 2 : 6}
      value={value} onChange={(event) => onChange(event.target.value)} spellCheck={false} />
  </section>;
}

export function CommentsPanel({ module, perform, instance, port }: {
  module: ModulePort; perform: Perform; instance: InstanceSnapshot; port?: MultimediaResourceDetailsPort | undefined;
}) {
  const detail = useResourceDetails(instance, port);
  return <section className="mm-comments" aria-label="只读评论">
    <header><h2>评论材料</h2><span>只读</span><IconButton icon={RefreshCw} label="刷新评论" disabled={detail.loading}
      onClick={() => detail.connected ? detail.refresh() : perform(() => module.reserve())} /></header>
    {detail.value && <p>{detail.value.source} · 资料更新 {formatResourceUpdatedAt(detail.value.updatedAt)}</p>}
    {detail.loading ? <p role="status">正在读取评论材料</p> : detail.error || detail.value?.commentsError
      ? <p role="status">{detail.error ?? detail.value?.commentsError}</p>
      : detail.value?.comments.length ? <div className="mm-comment-materials" role="list">
        {detail.value.comments.map(material => <article key={material.id} role="listitem">
          <header><h3>{material.title}</h3><span>{material.kind === "manual" ? "人工评论" : "引用评论材料"}</span></header>
          <p>{material.text}</p>{material.source && <small>{material.source}</small>}
          {!!material.provenance.length && <details><summary>来源记录</summary><pre>{material.provenance.join("\n\n")}</pre></details>}
        </article>)}
      </div> : <Empty icon={MessageCircle} title={detail.connected ? "暂无评论材料" : "评论材料尚未接入"} />}
  </section>;
}

function PreviewControls({ instance, module, perform, previewEntries, playlistId, onOpenFiles, onPreviewMutation }: {
  instance: InstanceSnapshot; module: ModulePort; perform: Perform; previewEntries: PlaylistEntry[];
  playlistId: string; onOpenFiles?: AppProps["onOpenFiles"]; onPreviewMutation?: AppProps["onPreviewMutation"];
}) {
  return <><div className="mm-list-toolbar"><span>预览素材 <small>独立预览来源</small></span>
    {onOpenFiles && <Command icon={FolderOpen} onClick={() => perform(onOpenFiles)}>打开文件</Command>}</div>
    {previewEntries.map((entry, index) => <MediaEntryRow key={entry.id} entry={entry} index={index}
      onPlay={() => perform(() => module.playEntries(instance.id, previewEntries, entry.id))}>
      <IconButton icon={Play} label={`预览 ${entry.title}`} onClick={() => perform(() => module.playEntries(instance.id, previewEntries, entry.id))} />
      <IconButton icon={Plus} label={`将 ${entry.title} 加入目标歌单`} disabled={!playlistId}
        onClick={() => perform(() => module.addToPlaylist(playlistId, [entry]))} />
    </MediaEntryRow>)}
    {!previewEntries.length && <Empty icon={FileAudio} title="暂无预览素材" />}
    {onPreviewMutation && <div className="mm-preview-simulation"><span>预览来源模拟</span>
      <IconButton icon={Pencil} label="模拟预览素材改名" onClick={() => perform(() => onPreviewMutation("rename"))} />
      <IconButton icon={Trash2} label="模拟预览资源失效" onClick={() => perform(() => onPreviewMutation("invalidate"))} />
      <IconButton icon={RotateCcw} label="恢复预览素材" onClick={() => perform(() => onPreviewMutation("restore"))} />
    </div>}
  </>;
}

function QueueControls({ instance, module, perform }: { instance: InstanceSnapshot; module: ModulePort; perform: Perform }) {
  const [saving, setSaving] = useState(false);
  const [clearing, setClearing] = useState(false);
  const playEntry = (entryId: string) => perform(() => module.playQueueEntry(instance.id, entryId));
  return <><div className="mm-list-toolbar"><span>{instance.context?.name ?? "当前播放队列"}</span>
    <div className="mm-queue-actions"><span>{instance.queue.length} 项</span>
      <IconButton icon={ListPlus} label="将队列另存为歌单" disabled={!instance.queue.length}
        onClick={() => { setClearing(false); setSaving(true); }} />
      <IconButton icon={ListX} label="清空播放队列" disabled={!instance.queue.length}
        onClick={() => { setSaving(false); setClearing(true); }} /></div></div>
    {saving && <PlaylistNameForm initial={instance.context?.name ?? "新歌单"} label="队列另存歌单名称"
      onCancel={() => setSaving(false)} onSubmit={name => perform(() => {
        if (module.saveQueueAsPlaylist(instance.id, name)) setSaving(false);
      })} />}
    {clearing && <div className="mm-queue-confirm" role="group" aria-label="确认清空播放队列"><span>停止播放并清空临时队列？</span>
      <IconButton icon={Check} label="确认清空播放队列" onClick={() => perform(() => { module.clearQueue(instance.id); setClearing(false); })} />
      <IconButton icon={X} label="取消清空播放队列" onClick={() => setClearing(false)} /></div>}
    {instance.queue.map((entry, index) => <MediaEntryRow key={entry.id} entry={entry} index={index}
      active={instance.currentEntryId === entry.id} onPlay={() => playEntry(entry.id)}>
      <IconButton icon={ArrowUp} label={`上移队列项 ${entry.title}`} disabled={index === 0}
        onClick={() => perform(() => module.moveQueueEntry(instance.id, entry.id, -1))} />
      <IconButton icon={ArrowDown} label={`下移队列项 ${entry.title}`} disabled={index === instance.queue.length - 1}
        onClick={() => perform(() => module.moveQueueEntry(instance.id, entry.id, 1))} />
      <IconButton icon={X} label={`从队列移除 ${entry.title}`}
        onClick={() => perform(() => module.removeQueueEntry(instance.id, entry.id))} />
    </MediaEntryRow>)}
    {!instance.queue.length && <Empty icon={ListMusic} title="播放队列为空" />}
  </>;
}

function TrackControls({ module, perform, onImportTrack, onToggleTracks, tracks = [], overlaySettings,
  onTrackEnabled, onTrackOffset, onRemoveTrack, onOverlaySettings }: {
  module: ModulePort; perform: Perform;
  onImportTrack?: AppProps["onImportTrack"]; onToggleTracks?: AppProps["onToggleTracks"];
  tracks?: AppProps["tracks"]; overlaySettings?: AppProps["overlaySettings"];
  onTrackEnabled?: AppProps["onTrackEnabled"]; onTrackOffset?: AppProps["onTrackOffset"];
  onRemoveTrack?: AppProps["onRemoveTrack"]; onOverlaySettings?: AppProps["onOverlaySettings"];
}) {
  const kindLabel = { subtitle: "字幕", lyric: "歌词", danmaku: "弹幕" };
  const updateSetting = (name: "densityPercent" | "regionPercent" | "opacityPercent", value: number) => {
    perform(() => overlaySettings && onOverlaySettings ? onOverlaySettings({ ...overlaySettings, [name]: value }) : module.reserve());
  };
  return <div className="mm-reserved-controls">
    <div><span>本地时间轴</span><Command icon={Captions} onClick={() => perform(() => onImportTrack ? onImportTrack("subtitle") : module.reserve())}>选择字幕</Command>
      <Command icon={Music2} onClick={() => perform(() => onImportTrack ? onImportTrack("lyric") : module.reserve())}>选择歌词</Command>
      <Command icon={MessagesSquare} onClick={() => perform(() => onImportTrack ? onImportTrack("danmaku") : module.reserve())}>选择弹幕</Command>
      <IconButton icon={Monitor} label="切换时间轴显示" onClick={() => perform(() => onToggleTracks ? onToggleTracks() : module.reserve())} /></div>
    {tracks.map(track => <div className="mm-track-row" key={track.id}>
      <label className="mm-track-toggle"><input type="checkbox" checked={track.enabled} disabled={!onTrackEnabled}
        aria-label={`显示${kindLabel[track.kind]} ${track.name}`}
        onChange={event => perform(() => onTrackEnabled?.(track.id, event.target.checked))} />
        <span title={track.name}>{kindLabel[track.kind]} · {track.name}<small>{track.cueCount} 条</small></span></label>
      <label className="mm-track-offset">偏移<input type="number" step={100} value={track.offsetMs}
        aria-label={`${kindLabel[track.kind]}偏移毫秒`} disabled={!onTrackOffset}
        onChange={event => perform(() => onTrackOffset?.(track.id, Number(event.target.value)))} /><span>ms</span></label>
      <IconButton icon={X} label={`移除${kindLabel[track.kind]} ${track.name}`} disabled={!onRemoveTrack}
        onClick={() => perform(() => onRemoveTrack?.(track.id))} />
    </div>)}
    {overlaySettings && <fieldset className="mm-overlay-settings"><legend>弹幕显示</legend>
      <label>密度<input type="range" min={10} max={100} step={1} value={overlaySettings.densityPercent}
        aria-label="弹幕密度" onChange={event => updateSetting("densityPercent", Number(event.target.value))} />
        <output>{overlaySettings.densityPercent}%</output></label>
      <label>区域<input type="range" min={25} max={100} step={1} value={overlaySettings.regionPercent}
        aria-label="弹幕区域" onChange={event => updateSetting("regionPercent", Number(event.target.value))} />
        <output>{overlaySettings.regionPercent}%</output></label>
      <label>不透明度<input type="range" min={10} max={100} step={1} value={overlaySettings.opacityPercent}
        aria-label="弹幕不透明度" onChange={event => updateSetting("opacityPercent", Number(event.target.value))} />
        <output>{overlaySettings.opacityPercent}%</output></label>
      <label>方向<select aria-label="弹幕方向" value={overlaySettings.direction}
        onChange={event => perform(() => onOverlaySettings ? onOverlaySettings({ ...overlaySettings,
          direction: event.target.value === "left_to_right" ? "left_to_right" : "right_to_left" }) : module.reserve())}>
        <option value="right_to_left">从右向左</option><option value="left_to_right">从左向右</option>
      </select></label>
    </fieldset>}
  </div>;
}

export function PlayerControls({ instance, snapshot, module, perform, previewEntries, onOpenFiles, onPreviewMutation,
  onImportTrack, onToggleTracks, tab, onTab, onAddCurrent, catalog, onBrowseResources, tracks, overlaySettings,
  onTrackEnabled, onTrackOffset, onRemoveTrack, onOverlaySettings, onShowDetails }: {
  instance: InstanceSnapshot; snapshot: ModuleSnapshot; module: ModulePort; perform: Perform;
  previewEntries?: AppProps["previewEntries"]; onOpenFiles?: AppProps["onOpenFiles"];
  onPreviewMutation?: AppProps["onPreviewMutation"]; tab: ControlTab; onTab: (tab: ControlTab) => void;
  onImportTrack?: AppProps["onImportTrack"]; onToggleTracks?: AppProps["onToggleTracks"];
  onAddCurrent: (playlistId: string) => void;
  catalog?: AppProps["catalog"]; onBrowseResources?: () => void;
  tracks?: AppProps["tracks"]; overlaySettings?: AppProps["overlaySettings"];
  onTrackEnabled?: AppProps["onTrackEnabled"]; onTrackOffset?: AppProps["onTrackOffset"];
  onRemoveTrack?: AppProps["onRemoveTrack"]; onOverlaySettings?: AppProps["onOverlaySettings"];
  onShowDetails?: () => void;
}) {
  const tabsId = useId();
  const [targetPlaylist, setTargetPlaylist] = useState("");
  const playlistId = snapshot.playlists.some((playlist) => playlist.id === targetPlaylist)
    ? targetPlaylist : snapshot.playlists[0]?.id ?? "";
  return <div className="mm-controls-panel">
    <header className="mm-current-resource">
      <div className="mm-current-cover">{instance.current?.cover ? <img src={instance.current.cover} alt="" /> : <Music2 aria-hidden="true" />}</div>
      <div className="mm-current-copy"><h2>{instance.current?.title ?? "未选择资源"}</h2>
        <p>{instance.current?.subtitle ?? instance.context?.name ?? "无播放队列"}</p></div>
      <div className="mm-current-actions">
        <select aria-label="目标歌单" value={playlistId} disabled={!snapshot.playlists.length}
          onChange={(event) => setTargetPlaylist(event.target.value)}>
          {!snapshot.playlists.length && <option value="">暂无歌单</option>}
          {snapshot.playlists.map((playlist) => <option key={playlist.id} value={playlist.id}>{playlist.name}</option>)}
        </select>
        <IconButton icon={Plus} label="添加当前资源到目标歌单" disabled={!instance.current || !playlistId}
          onClick={() => onAddCurrent(playlistId)} />
        <IconButton icon={Info} label="更多资源信息" onClick={() => perform(() => onShowDetails ? onShowDetails() : module.reserve())} />
      </div>
    </header>
    <TabBar idPrefix={tabsId} label="播放器控制分类" active={tab} onSelect={onTab} className="mm-control-tabs" tabs={[
      { id: "queue", label: "播放队列", Icon: ListMusic, count: instance.queue.length },
      { id: "preview", label: previewEntries ? "预览素材" : "资源与导入", Icon: FileAudio },
      { id: "settings", label: "更多控制", Icon: Settings2 },
    ]} />
    <div className="mm-control-content" role="tabpanel" id={`${tabsId}-panel-${tab}`} aria-labelledby={`${tabsId}-tab-${tab}`}>
      {tab === "queue" && <QueueControls key={instance.id} instance={instance} module={module} perform={perform} />}
      {tab === "preview" && previewEntries && <PreviewControls instance={instance} module={module} perform={perform}
        previewEntries={previewEntries} playlistId={playlistId} onOpenFiles={onOpenFiles} onPreviewMutation={onPreviewMutation} />}
      {tab === "preview" && !previewEntries && <div className="mm-list-toolbar"><span>音乐资源 <small>{catalog?.entries.length ?? 0} 项</small></span>
        <Command icon={FolderOpen} onClick={() => perform(() => onBrowseResources ? onBrowseResources() : module.reserve())}>资源目录</Command></div>}
      {tab === "settings" && <TrackControls module={module} perform={perform} onImportTrack={onImportTrack} onToggleTracks={onToggleTracks}
        tracks={tracks} overlaySettings={overlaySettings} onTrackEnabled={onTrackEnabled} onTrackOffset={onTrackOffset}
        onRemoveTrack={onRemoveTrack} onOverlaySettings={onOverlaySettings} />}
    </div>
  </div>;
}
