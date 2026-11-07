import { useEffect, useState, type ReactNode } from "react";
import {
  ArrowDown, ArrowLeft, ArrowRight, ArrowUp, AudioLines, Check, ChevronRight, FileAudio, FolderOpen, Globe2,
  History, Info, ListMusic, Pencil, Play, Plus, RefreshCw, Search, Trash2, X,
} from "lucide-react";
import {
  type InstanceSnapshot, type ModulePort,
  type ModuleSnapshot, type PlaylistEntry, type RecentEntry, type ResourceRef, resourceKey,
} from "../contracts.js";
import { recentPlaylistEntry } from "../adapters/recent-playback.js";
import { Command, Empty, IconButton } from "./common.js";
import type { AppProps, BrowserView, Perform, ResourceInspection } from "./types.js";

export function MediaEntryRow({ entry, index, active = false, selected = false, onInspect, onPlay, children }: {
  entry: PlaylistEntry; index: number; active?: boolean; selected?: boolean; onInspect?: () => void;
  onPlay: () => void; children?: ReactNode;
}) {
  const invalid = entry.availability === "invalid";
  return <div className={`mm-entry-row ${active ? "is-active" : ""} ${selected ? "is-selected" : ""} ${invalid ? "is-invalid" : ""}`}>
    <span className="mm-entry-order">{active ? <AudioLines aria-hidden="true" /> : index + 1}</span>
    <div className="mm-entry-cover">{entry.cover ? <img src={entry.cover} alt="" /> : <FileAudio aria-hidden="true" />}</div>
    <button type="button" className="mm-entry-name" onClick={onInspect ?? onPlay} onDoubleClick={onInspect ? onPlay : undefined}
      aria-label={onInspect ? `查看 ${entry.title}` : undefined} aria-pressed={onInspect ? selected : undefined}
      title={entry.message || entry.title}>
      <strong>{entry.title}</strong><small>{entry.message || entry.subtitle || (invalid ? "资源已失效" : "")}</small>
    </button>
    <div className="mm-entry-actions">{children}</div>
  </div>;
}

export function PlaylistNameForm({ initial, label, onSubmit, onCancel }: {
  initial: string; label: string; onSubmit: (name: string) => void; onCancel: () => void;
}) {
  const [name, setName] = useState(initial);
  return <form className="mm-name-form" onSubmit={(event) => { event.preventDefault(); if (name.trim()) onSubmit(name.trim()); }}>
    <input autoFocus aria-label={label} placeholder="歌单名称" value={name} maxLength={80}
      onChange={(event) => setName(event.target.value)} />
    <button className="mm-icon-button" type="submit" title="确定" aria-label="确定" disabled={!name.trim()}><Check aria-hidden="true" /></button>
    <IconButton icon={X} label="取消" onClick={onCancel} />
  </form>;
}

export function BrowserPage({ browser, playlistId, instance, snapshot, module, perform, onBack, onPlaylist, onAddCurrent,
  catalog, onUseResource, selectedRef, onInspect, hidden = false }: {
  browser: Exclude<BrowserView, "player" | "details">; playlistId: string | null; instance: InstanceSnapshot;
  snapshot: ModuleSnapshot; module: ModulePort; perform: Perform; onBack: () => void;
  onPlaylist: (id: string | null) => void; onAddCurrent: (playlistId: string) => void;
  catalog?: AppProps["catalog"]; onUseResource?: AppProps["onUseResource"];
  selectedRef?: ResourceRef | null; onInspect: (item: ResourceInspection, showDetails?: boolean) => void; hidden?: boolean;
}) {
  const [query, setQuery] = useState("");
  const [creating, setCreating] = useState(false);
  const [renaming, setRenaming] = useState<string | null>(null);
  const [deleting, setDeleting] = useState<string | null>(null);
  const filters = browser === "resources" ? catalog?.filters : undefined;
  const pagination = browser === "resources" ? catalog?.pagination : undefined;
  const activateCatalog = browser === "resources" ? catalog?.activate : undefined;
  const catalogQuery = filters?.query;
  useEffect(() => activateCatalog?.(), [activateCatalog]);
  useEffect(() => { if (catalogQuery !== undefined) setQuery(catalogQuery); }, [catalogQuery]);
  const playlist = browser === "playlists" ? snapshot.playlists.find((item) => item.id === playlistId) : undefined;
  const title = playlist?.name ?? { resources: "资源目录", playlists: "我的歌单", recent: "最近播放" }[browser];
  const search = query.trim().toLocaleLowerCase();
  const match = (text: string) => text.toLocaleLowerCase().includes(search);
  const entries = playlist?.entries.filter((entry) => match(`${entry.title} ${entry.subtitle ?? ""}`)) ?? [];
  const playlists = snapshot.playlists.filter((item) => match(item.name));
  const recent = snapshot.recent.filter((item) => match(item.title));
  const resources = filters ? catalog?.entries ?? [] : catalog?.entries.filter(entry => match(`${entry.title} ${entry.subtitle ?? ""}`)) ?? [];
  const directories = filters ? catalog?.directories ?? [] : catalog?.directories?.filter(directory => match(`${directory.title} ${directory.subtitle}`)) ?? [];
  const navigation = browser === "resources" ? catalog?.navigation : undefined;
  const selected = (ref: ResourceRef) => Boolean(selectedRef && resourceKey(selectedRef) === resourceKey(ref));
  const playing = (ref: ResourceRef) => Boolean(instance.current && resourceKey(instance.current.ref) === resourceKey(ref));
  const playPlaylist = (id: string, entryId?: string) => perform(async () => {
    await module.playPlaylist(instance.id, id, entryId);
    onBack();
  });
  const playRecent = (item: RecentEntry) => perform(async () => {
    const current = module.snapshot();
    const recent = current.recent.find(row => resourceKey(row.ref) === resourceKey(item.ref));
    if (!recent) { module.notify("播放记录已更新，请重新选择"); return; }
    const source = recentPlaylistEntry(current.playlists, recent);
    if (source) await module.playPlaylist(instance.id, source.playlistId, source.entryId);
    else if (recent.ref.kind === "preview") await module.playEntries(instance.id, [{
      id: `recent-${recent.playedAt}`, ref: recent.ref, title: recent.title, availability: "unchecked",
    }]);
    else if (onUseResource) await onUseResource(recent.ref, instance.id);
    else await module.playResourceQueue(instance.id, { entries: [{
      id: `recent-${recent.playedAt}`, ref: recent.ref, title: recent.title, availability: "unchecked",
    }], context: { kind: "resource", id: `recent-${recent.playedAt}`, name: "最近播放" } });
    onBack();
  });
  const playResource = (entry: PlaylistEntry) => perform(async () => {
    if (!onUseResource) throw new Error("资源使用入口尚未接入");
    await onUseResource(entry.ref, instance.id);
    onBack();
  });
  return <section className="mm-browser-page" aria-label={title} hidden={hidden}>
    <header className="mm-browser-header">
      <IconButton icon={ArrowLeft} label={playlist ? "返回我的歌单" : "返回播放器"}
        onClick={() => playlist ? onPlaylist(null) : onBack()} />
      <div><h1>{title}</h1><p>{browser === "resources" ? `${pagination ? "本页 " : ""}${directories.length ? `${directories.length} 个资源包 · ` : ""}${catalog?.entries.length ?? 0} 项资源` : playlist ? `${playlist.entries.length} 项资源` :
        browser === "playlists" ? `${snapshot.playlists.length} 个歌单` : `${snapshot.recent.length} 项播放记录`}</p></div>
      {pagination && <nav className="mm-catalog-pagination" aria-label="资源目录分页">
        <IconButton icon={ArrowLeft} label="上一页资源" disabled={catalog?.loading || !pagination.hasPrevious}
          onClick={() => perform(() => pagination.previous())} />
        <span aria-label={`第 ${pagination.page} 页`}>{pagination.page}</span>
        <IconButton icon={ArrowRight} label="下一页资源" disabled={catalog?.loading || !pagination.hasNext}
          onClick={() => perform(() => pagination.next())} />
      </nav>}
      {browser === "resources" && <IconButton icon={RefreshCw} label="读取资源目录" disabled={catalog?.loading}
        onClick={() => perform(() => catalog?.reload ? catalog.reload() : module.reserve())} />}
      {browser === "playlists" && !playlist && <Command icon={Plus} onClick={() => setCreating(true)}>新建歌单</Command>}
      {playlist && <IconButton icon={Plus} label="添加当前资源到歌单" disabled={!instance.current}
        onClick={() => onAddCurrent(playlist.id)} />}
      {playlist && <IconButton icon={Play} label="播放歌单" disabled={!playlist.entries.length}
        onClick={() => playPlaylist(playlist.id)} />}
    </header>
    {filters && <div className="mm-catalog-filters">
      <div className="mm-catalog-sources" role="group" aria-label="资源来源">
        <button type="button" aria-pressed={filters.source === "local"} onClick={() => perform(() => filters.selectSource("local"))}>
          <FolderOpen aria-hidden="true" /><span>本地</span></button>
        <button type="button" aria-pressed={filters.source === "external"} onClick={() => perform(() => filters.selectSource("external"))}>
          <Globe2 aria-hidden="true" /><span>外部</span></button>
      </div>
      {filters.source === "external" && <>
        <select aria-label="外部媒体目录" value={filters.moduleId ?? ""} disabled={catalog?.loading || filters.modules.length === 0}
          onChange={event => { const value = event.target.value; perform(() => filters.selectModule(value)); }}>
          {filters.moduleId === null && <option value="">外部目录</option>}
          {filters.modules.map(module => <option key={module.id} value={module.id}>{module.label}</option>)}
        </select>
        <select aria-label="外部媒体来源" value={filters.providerId ?? ""} disabled={catalog?.loading || filters.providers.length === 0}
          onChange={event => { const value = event.target.value; perform(() => filters.selectProvider(value || null)); }}>
          <option value="">全部来源</option>
          {filters.providers.map(provider => <option key={provider.id} value={provider.id}>{provider.label}</option>)}
        </select>
      </>}
    </div>}
    {navigation && <nav className="mm-catalog-path" aria-label="外部资源路径">
      <IconButton icon={ArrowLeft} label="返回上级目录" disabled={!navigation.parent} onClick={() => perform(() => navigation.back())} />
      <ol><li>{navigation.parent
        ? <button type="button" aria-label="返回外部目录" title={navigation.rootLabel} onClick={() => perform(() => navigation.back())}>{navigation.rootLabel}</button>
        : <span aria-current="page" title={navigation.rootLabel}>{navigation.rootLabel}</span>}</li>
        {navigation.parent && <li><ChevronRight aria-hidden="true" /><span aria-current="page" title={navigation.parent.title}>{navigation.parent.title}</span></li>}
      </ol>
    </nav>}
    <div className="mm-browser-search">{!filters && <Search aria-hidden="true" />}
      <input type="search" aria-label={filters ? "搜索资源目录" : "搜索当前列表"} placeholder={filters ? "搜索资源目录" : "搜索当前列表"} value={query}
        maxLength={filters ? 256 : undefined} onChange={(event) => setQuery(event.target.value)}
        onKeyDown={event => { if (filters && event.key === "Enter") { event.preventDefault(); perform(() => filters.search(query)); } }} />
      {filters && <IconButton icon={Search} label="搜索资源目录" disabled={catalog?.loading} onClick={() => perform(() => filters.search(query))} />}
    </div>
    <div className="mm-browser-list">
      {browser === "resources" && catalog?.loading && <Empty icon={RefreshCw} title="正在读取资源" />}
      {browser === "resources" && catalog?.message && <p role="status">{catalog.message}</p>}
      {browser === "resources" && catalog?.error && <p role="alert">{catalog.error}</p>}
      {browser === "resources" && directories.map(directory => <button type="button" className="mm-catalog-directory" key={directory.id}
        aria-label={`打开资源包 ${directory.title}`} title={directory.title} disabled={catalog?.loading || !navigation}
        onClick={() => perform(() => navigation?.enter(directory.id))}>
        <span className="mm-catalog-directory-art">{directory.cover ? <img src={directory.cover} alt="" /> : <FolderOpen aria-hidden="true" />}</span>
        <span className="mm-catalog-directory-name"><strong>{directory.title}</strong><small>{directory.subtitle}</small></span>
        <ChevronRight aria-hidden="true" />
      </button>)}
      {browser === "resources" && resources.map((entry, index) => <MediaEntryRow key={entry.id} entry={entry} index={index}
        active={playing(entry.ref)} selected={selected(entry.ref)} onInspect={() => onInspect(entry)}
        onPlay={() => onUseResource && playResource(entry)}>
        <IconButton icon={Info} label={`查看 ${entry.title} 信息`} onClick={() => onInspect(entry, true)} />
        <IconButton icon={Play} label={`播放 ${entry.title}`}
          disabled={!onUseResource} onClick={() => playResource(entry)} /></MediaEntryRow>)}
      {browser === "resources" && !catalog?.loading && !catalog?.error && !resources.length && !directories.length && <Empty icon={FolderOpen}
        title={filters ? pagination?.hasNext ? "本页暂无媒体资源" : filters.query ? "没有匹配的媒体资源" : "暂无媒体资源"
          : query ? "没有匹配的资源" : catalog ? "暂无音乐资源" : "资源服务尚未接入"} />}
      {creating && browser === "playlists" && !playlist && <PlaylistNameForm initial="新歌单" label="新歌单名称"
        onCancel={() => setCreating(false)} onSubmit={(name) => perform(() => {
          const id = module.createPlaylist(name); if (id) { setCreating(false); onPlaylist(id); }
        })} />}
      {browser === "playlists" && !playlist && playlists.map((item) => <div className="mm-playlist-row" key={item.id}>
        <div className="mm-playlist-art"><ListMusic aria-hidden="true" /></div>
        {renaming === item.id ? <PlaylistNameForm initial={item.name} label="歌单名称" onCancel={() => setRenaming(null)}
          onSubmit={(name) => perform(() => { module.renamePlaylist(item.id, name); setRenaming(null); })} /> :
          <button type="button" className="mm-playlist-name" onClick={() => onPlaylist(item.id)}>
            <strong>{item.name}</strong><small>{item.entries.length} 项资源</small></button>}
        {deleting === item.id ? <div className="mm-delete-confirm"><span>删除歌单？</span>
          <IconButton icon={Check} label={`确认删除 ${item.name}`} onClick={() => perform(() => { module.deletePlaylist(item.id); setDeleting(null); })} />
          <IconButton icon={X} label="取消删除" onClick={() => setDeleting(null)} /></div> : <div className="mm-row-actions">
          <IconButton icon={Play} label={`播放 ${item.name}`} disabled={!item.entries.length}
            onClick={() => playPlaylist(item.id)} />
          <IconButton icon={Pencil} label={`重命名 ${item.name}`} onClick={() => setRenaming(item.id)} />
          <IconButton icon={Trash2} label={`删除 ${item.name}`} onClick={() => setDeleting(item.id)} />
        </div>}
      </div>)}
      {browser === "playlists" && !playlist && !playlists.length && !creating && <Empty icon={ListMusic}
        title={query ? "没有匹配的歌单" : "还没有歌单"}>{!query && <Command icon={Plus} onClick={() => setCreating(true)}>新建歌单</Command>}</Empty>}
      {playlist && entries.map((entry) => <MediaEntryRow key={entry.id} entry={entry} index={playlist.entries.indexOf(entry)}
        active={playing(entry.ref)} selected={selected(entry.ref)} onInspect={() => onInspect(entry)}
        onPlay={() => playPlaylist(playlist.id, entry.id)}>
        <IconButton icon={Info} label={`查看 ${entry.title} 信息`} onClick={() => onInspect(entry, true)} />
        <IconButton icon={Play} label={`播放 ${entry.title}`} onClick={() => playPlaylist(playlist.id, entry.id)} />
        <IconButton icon={ArrowUp} label={`上移 ${entry.title}`} disabled={playlist.entries[0]?.id === entry.id}
          onClick={() => perform(() => module.movePlaylistEntry(playlist.id, entry.id, -1))} />
        <IconButton icon={ArrowDown} label={`下移 ${entry.title}`} disabled={playlist.entries.at(-1)?.id === entry.id}
          onClick={() => perform(() => module.movePlaylistEntry(playlist.id, entry.id, 1))} />
        <IconButton icon={Trash2} label={`从歌单移除 ${entry.title}`} onClick={() => perform(() => module.removeFromPlaylist(playlist.id, entry.id))} />
      </MediaEntryRow>)}
      {playlist && !entries.length && <Empty icon={ListMusic} title={query ? "没有匹配的资源" : "歌单为空"}>
        {!query && <Command icon={Plus} disabled={!instance.current} onClick={() => onAddCurrent(playlist.id)}>添加当前资源</Command>}
      </Empty>}
      {browser === "recent" && recent.map((item) => <div className={`mm-recent-row ${selected(item.ref) ? "is-selected" : ""}`}
        key={`${JSON.stringify(item.ref)}-${item.playedAt}`}>
        <History aria-hidden="true" /><button type="button" aria-label={`查看 ${item.title}`} aria-pressed={selected(item.ref)}
          onClick={() => onInspect(item)} onDoubleClick={() => playRecent(item)}><strong>{item.title}</strong>
          <small>{item.context?.name ?? "来源未记录"} · {new Date(item.playedAt).toLocaleString("zh-CN", { month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit" })}</small></button>
        <IconButton icon={Info} label={`查看 ${item.title} 信息`} onClick={() => onInspect(item, true)} />
        <IconButton icon={Play} label={`播放 ${item.title}`} onClick={() => playRecent(item)} />
      </div>)}
      {browser === "recent" && !recent.length && <Empty icon={History} title={query ? "没有匹配的播放记录" : "还没有播放记录"} />}
    </div>
  </section>;
}
