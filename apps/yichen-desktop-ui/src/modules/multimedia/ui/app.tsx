import { useCallback, useEffect, useId, useRef, useState } from "react";
import { resourceKey } from "../contracts.js";
import { Info, MessageCircle, Music2, NotebookPen, Plus, SlidersHorizontal, X } from "lucide-react";
import { Command, Empty, IconButton, TabBar } from "./common.js";
import { BrowserPage } from "./library.js";
import { CommentsPanel, NoteEditor, PlayerControls } from "./panels.js";
import { MediaStage, Transport } from "./playback.js";
import { ModuleRail, PresentationHeader, ResourceSidebar } from "./shell.js";
import { ResourceDetails } from "./resource-details.js";
import { inspectionResource } from "./use-resource-details.js";
import type { AppProps, BrowserView, ControlTab, LowerTab, Perform, ResourceInspection } from "./types.js";
import "./app.css";

export type { AppProps } from "./types.js";

interface NavigationState {
  module: AppProps["module"];
  instanceId: string | undefined;
  browser: BrowserView;
  playlistId: string | null;
  inspection: ResourceInspection | null;
  detailsBack: Exclude<BrowserView, "details">;
}

function initialNavigation(module: AppProps["module"], instanceId: string | undefined): NavigationState {
  return { module, instanceId, browser: "player", playlistId: null, inspection: null, detailsBack: "player" };
}

export function App({ module, previewEntries, onOpenFiles, onPreviewMutation, onImportTrack, onToggleTracks,
  onToggleSubtitles, onToggleDanmaku, catalog, onUseResource, tracks, overlaySettings, onTrackEnabled,
  onTrackOffset, onRemoveTrack, onOverlaySettings, onFullscreen, lyrics, onSeekLyric, instanceId, displayMode, showModuleRail = true,
  onDisplayModeChange, resourceDetails }: AppProps) {
  const lowerTabsId = useId();
  const [snapshot, setSnapshot] = useState(() => module.snapshot());
  const instance = snapshot.instances.find((item) => item.id === (instanceId ?? snapshot.activeInstanceId));
  const [navigation, setNavigation] = useState(() => initialNavigation(module, instance?.id));
  const view = navigation.module === module && navigation.instanceId === instance?.id
    ? navigation : initialNavigation(module, instance?.id);
  const { browser, playlistId, inspection, detailsBack } = view;
  const [lowerTab, setLowerTab] = useState<LowerTab>("controls");
  const [controlTab, setControlTab] = useState<ControlTab>("queue");
  const [localNotice, setLocalNotice] = useState<string | null>(null);
  const [draftOverrides, setDraftOverrides] = useState<Record<string, string>>({});
  const revealing = useRef<AbortController | null>(null);
  useEffect(() => {
    setNavigation(previous => previous.module === module && previous.instanceId === instance?.id
      ? previous : initialNavigation(module, instance?.id));
  }, [module, instance?.id]);
  useEffect(() => {
    const update = () => setSnapshot(module.snapshot());
    const unsubscribe = module.subscribe(update);
    update();
    return unsubscribe;
  }, [module]);
  const perform = useCallback<Perform>((action) => {
    const fail = (error: unknown) => {
      const message = error instanceof Error ? error.message : "操作未完成，请重试";
      try { module.notify(message); } catch { setLocalNotice(message); }
    };
    try { Promise.resolve(action()).catch(fail); } catch (error) { fail(error); }
  }, [module]);
  useEffect(() => {
    setDraftOverrides((previous) => {
      const next = { ...previous };
      let changed = false;
      for (const [id, text] of Object.entries(previous)) {
        const current = snapshot.instances.find((instance) => instance.id === id);
        if (!current || current.note === text) { delete next[id]; changed = true; }
      }
      return changed ? next : previous;
    });
  }, [snapshot.instances]);
  const notice = localNotice ?? snapshot.notice;
  useEffect(() => {
    if (!notice) return;
    const timer = window.setTimeout(() => {
      setLocalNotice(null);
      perform(() => module.dismissNotice());
    }, 6000);
    return () => window.clearTimeout(timer);
  }, [notice, module, perform]);
  const mode = displayMode ?? instance?.mode ?? "page";
  const navigate = (patch: Partial<Pick<NavigationState, "browser" | "playlistId" | "inspection" | "detailsBack">>) => {
    setNavigation(previous => ({ ...(previous.module === module && previous.instanceId === instance?.id
      ? previous : initialNavigation(module, instance?.id)), ...patch }));
  };
  const browse = (browser: BrowserView) => navigate({ browser, playlistId: null, inspection: null });
  const returnToPlayer = () => navigate({ browser: "player", inspection: null });
  const showDetails = () => navigate({ browser: "details", detailsBack: browser === "details" ? detailsBack : browser });
  const showCurrentDetails = () => navigate({ browser: "details", inspection: null, detailsBack: "player" });
  const inspect = (item: ResourceInspection, showDetails = false) => navigate({
    inspection: { ...item, ref: { ...item.ref } },
    ...(showDetails ? { browser: "details", detailsBack: browser === "details" ? detailsBack : browser } : {}),
  });
  const choosePreview = () => {
    if (previewEntries) { returnToPlayer(); setLowerTab("controls"); setControlTab("preview"); }
    else browse("resources");
  };
  const editNote = (text: string) => {
    if (!instance) return;
    setDraftOverrides((previous) => ({ ...previous, [instance.id]: text }));
    perform(() => module.setNote(instance.id, text));
  };
  const addCurrent = (target: string) => {
    if (!instance?.current) return;
    const current = instance.current;
    const entry = instance.queue.find((item) => item.id === instance.currentEntryId) ?? {
      id: `current-${JSON.stringify(current.ref)}`, ref: current.ref, title: current.title,
      subtitle: current.subtitle, cover: current.cover, resourceRevision: current.revision,
      availability: "available" as const,
    };
    perform(() => module.addToPlaylist(target, [entry]));
  };
  const note = instance ? draftOverrides[instance.id] ?? instance.note : "";
  const mediaVisible = mode !== "audio" && browser === "player";
  const inspectedResource = instance ? inspectionResource(instance, inspection) : null;
  const revealKey = instance && inspectedResource ? JSON.stringify([
    instance.id, instance.generation, resourceKey(inspectedResource.ref), inspectedResource.revision,
  ]) : "";
  useEffect(() => () => revealing.current?.abort(), [module, revealKey]);
  const revealLocation = resourceDetails && instance && inspectedResource?.revision.trim() && inspectedResource.ref.kind === "local" ? async (mode: "open_directory" | "select_target" = "select_target") => {
    const current = inspectedResource;
    revealing.current?.abort();
    const controller = new AbortController(); revealing.current = controller;
    const matches = () => {
      const live = module.snapshot().instances.find(item => item.id === instance.id);
      return live?.generation === instance.generation && live?.current?.revision === current.revision &&
        resourceKey(live.current.ref) === resourceKey(current.ref);
    };
    if (!matches()) throw new Error("资源来源已切换");
    const unsubscribe = module.subscribe(() => { if (!matches()) controller.abort(); });
    try { await resourceDetails.reveal(current, mode, controller.signal); }
    finally { unsubscribe(); if (revealing.current === controller) revealing.current = null; }
  } : undefined;
  const listBrowser = browser === "details" ? detailsBack : browser;
  const detailsBackLabel = { player: "返回播放器", resources: "返回资源目录", playlists: playlistId ? "返回歌单" : "返回我的歌单", recent: "返回最近播放" }[detailsBack];
  return <div className={`mm-app mm-mode-${mode}${browser === "player" ? "" : " mm-browsing"}${showModuleRail ? "" : " mm-projected"}`} data-display-mode={mode}>
    <div className="mm-shell">
    {showModuleRail && <ModuleRail snapshot={snapshot} module={module} perform={perform} />}
    <section className="mm-workbench" aria-label="多媒体工作区">
      <PresentationHeader instance={instance} mode={mode} onModeChange={onDisplayModeChange} module={module} perform={perform} />
      {instance ? <div className="mm-workspace-body">
        {mode === "page" && <ResourceSidebar instance={instance} snapshot={snapshot} browser={browser}
          onBrowse={browse} module={module} perform={perform} resourceCount={catalog?.entries.length ?? 0}
          hasResourceDetails={Boolean(resourceDetails)} onRevealLocation={revealLocation}
          inspection={inspection} onShowDetails={showDetails} />}
        <main className="mm-main">
          <section className="mm-watch-area" aria-label="播放器与资源列表">
            <div className="mm-player-projection" hidden={browser !== "player"}>
              <div className="mm-view-left">
                <MediaStage instance={instance} module={module} perform={perform}
                  visible={mediaVisible} onChoosePreview={choosePreview} chooseLabel={previewEntries ? "预览素材" : "资源目录"}
                  lyrics={lyrics} onSeekLyric={onSeekLyric} />
                <Transport instance={instance} module={module} perform={perform} compact={mode !== "page"}
                  onImportTrack={onImportTrack} onToggleTracks={onToggleTracks} onToggleSubtitles={onToggleSubtitles}
                  onToggleDanmaku={onToggleDanmaku} onFullscreen={onFullscreen} onBrowseResources={() => browse("resources")}
                  onShowDetails={showCurrentDetails} />
              </div>
              {(mode === "compact" || mode === "study") && <NoteEditor instance={instance}
                value={note} onChange={editNote} variant={mode} />}
            </div>
            {browser === "details" && <ResourceDetails instance={instance} inspection={inspection} port={resourceDetails}
              perform={perform} onReveal={revealLocation} backLabel={detailsBackLabel} onBack={() => navigate({ browser: detailsBack })} />}
            {listBrowser !== "player" && <BrowserPage key={`${instance.id}-${listBrowser}-${playlistId ?? "root"}`}
              browser={listBrowser} playlistId={playlistId} instance={instance} snapshot={snapshot} hidden={browser === "details"}
              module={module} perform={perform} onBack={returnToPlayer} selectedRef={inspection?.ref ?? null} onInspect={inspect}
              onPlaylist={playlistId => navigate({ playlistId, inspection: null })} onAddCurrent={addCurrent} catalog={catalog} onUseResource={onUseResource} />}
          </section>
          {mode === "page" && <section className="mm-lower-panel" aria-label="日志、评论与播放器控制">
            <TabBar idPrefix={lowerTabsId} label="日志、评论与播放器控制" active={lowerTab} onSelect={setLowerTab} tabs={[
              { id: "notes", label: "日志", Icon: NotebookPen },
              { id: "comments", label: "评论", Icon: MessageCircle },
              { id: "controls", label: "播放器控制", Icon: SlidersHorizontal },
            ]} />
            <div className="mm-lower-content" role="tabpanel" id={`${lowerTabsId}-panel-${lowerTab}`} aria-labelledby={`${lowerTabsId}-tab-${lowerTab}`}>
              {lowerTab === "notes" && <NoteEditor instance={instance} value={note} onChange={editNote} />}
              {lowerTab === "comments" && <CommentsPanel module={module} instance={instance} port={resourceDetails} perform={perform} />}
              {lowerTab === "controls" && <PlayerControls instance={instance} snapshot={snapshot}
                module={module} perform={perform} previewEntries={previewEntries} onOpenFiles={onOpenFiles}
                onPreviewMutation={onPreviewMutation} onImportTrack={onImportTrack} onToggleTracks={onToggleTracks}
                tab={controlTab} onTab={setControlTab} onAddCurrent={addCurrent} catalog={catalog} onBrowseResources={() => browse("resources")}
                tracks={tracks} overlaySettings={overlaySettings} onTrackEnabled={onTrackEnabled}
                onTrackOffset={onTrackOffset} onRemoveTrack={onRemoveTrack} onOverlaySettings={onOverlaySettings}
                onShowDetails={showCurrentDetails} />}
            </div>
          </section>}
        </main>
      </div> : <Empty icon={Music2} title="没有打开的多媒体实例">
        <Command icon={Plus} primary onClick={() => perform(() => module.createInstance())}>新建实例</Command>
      </Empty>}
    </section>
    </div>
    {notice && <div className="mm-toast" role="status"><Info aria-hidden="true" /><span>{notice}</span>
      <IconButton icon={X} label="关闭提示" onClick={() => { setLocalNotice(null); perform(() => module.dismissNotice()); }} /></div>}
  </div>;
}
