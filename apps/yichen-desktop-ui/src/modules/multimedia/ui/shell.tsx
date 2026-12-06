import {
  AudioLines, Columns2, FolderOpen, HardDrive, History, Info, ListMusic,
  Monitor, Music2, PictureInPicture2, Plus, X, ChevronRight, type LucideIcon,
} from "lucide-react";
import type { DisplayMode, InstanceSnapshot, ModulePort, ModuleSnapshot } from "../contracts.js";
import { IconButton, statusLabel } from "./common.js";
import type { BrowserView, Perform, ResourceInspection } from "./types.js";
import { inspectionResource } from "./use-resource-details.js";

const MODES: { id: DisplayMode; label: string; Icon: LucideIcon }[] = [
  { id: "page", label: "整页", Icon: Monitor },
  { id: "compact", label: "小窗", Icon: PictureInPicture2 },
  { id: "audio", label: "音频", Icon: AudioLines },
  { id: "study", label: "学习", Icon: Columns2 },
];

export function PresentationHeader({ instance, module, perform, mode, onModeChange }: {
  instance?: InstanceSnapshot | undefined; module: ModulePort; perform: Perform;
  mode?: DisplayMode | undefined; onModeChange?: ((mode: DisplayMode) => void | Promise<void>) | undefined;
}) {
  return <header className="mm-presentation-header"><h1>{instance?.name ?? "多媒体"}</h1>
    {instance && <span className="mm-instance-state">{statusLabel(instance)}</span>}
    <div className="mm-mode-controls" role="group" aria-label="显示模式">
      {MODES.map(({ id, label, Icon }) => <button type="button" key={id} title={label}
        aria-label={`${label}显示`} aria-pressed={(mode ?? instance?.mode) === id} disabled={!instance}
        className={(mode ?? instance?.mode) === id ? "is-active" : ""}
        onClick={() => instance && perform(() => onModeChange ? onModeChange(id) : module.setMode(instance.id, id))}>
        <Icon aria-hidden="true" /><span>{label}</span></button>)}
    </div>
  </header>;
}

export function ModuleRail({ snapshot, module, perform }: {
  snapshot: ModuleSnapshot; module: ModulePort; perform: Perform;
}) {
  return <aside className="mm-module-rail" aria-label="模块">
    <h2 className="mm-module-heading">模块</h2>
    <button type="button" className="mm-module-link is-active" title="多媒体"
      onClick={() => perform(() => module.selectInstance(snapshot.activeInstanceId))}>
      <Music2 aria-hidden="true" /><span>多媒体</span>
    </button>
    <div className="mm-instance-heading"><span>实例</span>
      <span className="mm-count">{snapshot.instances.length}/5</span>
      <IconButton icon={Plus} label="新建多媒体实例" disabled={snapshot.instances.length >= 5}
        onClick={() => perform(() => module.createInstance())} />
    </div>
    <div className="mm-instance-list" aria-label="多媒体实例">
      {snapshot.instances.map((instance, index) => <div key={instance.id}
        className={`mm-instance-row ${snapshot.activeInstanceId === instance.id ? "is-active" : ""}`}>
        <button type="button" className="mm-instance-select" title={instance.name}
          aria-label={`切换到 ${instance.name}`} aria-current={snapshot.activeInstanceId === instance.id ? "true" : undefined}
          onClick={() => perform(() => module.selectInstance(instance.id))}>
          <span className={`mm-instance-number ${instance.media.status === "playing" ? "is-playing" : ""}`}>
            {instance.media.status === "playing" ? <AudioLines aria-hidden="true" /> : index + 1}
          </span><span className="mm-instance-name">{instance.name}</span>
        </button>
        <IconButton icon={X} label={`关闭实例 ${instance.name}`}
          onClick={() => perform(() => module.destroyInstance(instance.id))} />
      </div>)}
    </div>
    <div className="mm-module-footer"><HardDrive aria-hidden="true" /><span>本机工作区</span></div>
  </aside>;
}

export function ResourceSidebar({ instance, snapshot, browser, onBrowse, module, perform, resourceCount = 0, onShowDetails, hasResourceDetails, onRevealLocation, inspection }: {
  instance: InstanceSnapshot; snapshot: ModuleSnapshot; browser: BrowserView;
  onBrowse: (view: BrowserView) => void; module: ModulePort; perform: Perform;
  resourceCount?: number;
  onShowDetails?: () => void;
  hasResourceDetails?: boolean;
  onRevealLocation?: (() => void | Promise<void>) | undefined;
  inspection?: ResourceInspection | null;
}) {
  const current = inspectionResource(instance, inspection);
  const displayed = current ?? inspection;
  const links: { view: BrowserView; title: string; Icon: LucideIcon; count: number }[] = [
    { view: "resources", title: "资源目录", Icon: FolderOpen, count: resourceCount },
    { view: "playlists", title: "我的歌单", Icon: ListMusic, count: snapshot.playlists.length },
    { view: "recent", title: "最近播放", Icon: History, count: snapshot.recent.length },
  ];
  return <aside className="mm-resource-sidebar" aria-label="资源导航">
    <nav className="mm-resource-navigation" aria-label="媒体列表">
      {links.map(({ view, title, Icon, count }) => <button type="button" key={view} title={title}
        aria-label={title} className={`mm-rail-link ${browser === view ? "is-active" : ""}`}
        onClick={() => onBrowse(view)}><Icon aria-hidden="true" /><span>{title}</span><small>{count}</small></button>)}
    </nav>
    <section className="mm-inspector" aria-label="资源信息">
      <div className="mm-inspector-heading"><span>{inspection ? "选中资源" : "资源信息"}</span>
        <IconButton icon={Info} label={inspection ? "查看选中资源信息" : "查看当前资源信息"}
        onClick={() => perform(() => onShowDetails ? onShowDetails() : module.reserve())} /></div>
      <h2 title={displayed?.title} aria-live="polite">{displayed?.title ?? "未选择资源"}</h2>
      <dl>
        <div><dt>来源</dt><dd>{displayed ? displayed.ref.kind === "preview" ? "预览素材" : "资源引用" : "未选择"}</dd></div>
        <div><dt>播放位置</dt><dd>{current ? instance.context?.name ?? "无播放队列" : "--"}</dd></div>
        <div><dt>格式</dt><dd>{current?.mimeType ?? "--"}</dd></div>
        {current?.location && <div><dt>位置</dt><dd>{current.location}</dd></div>}
        {inspection && !current && <div><dt>资料</dt><dd>尚未取得完整资料</dd></div>}
      </dl>
      <button type="button" className="mm-info-link" aria-label="资源凭证"
        disabled={!hasResourceDetails || !current?.revision.trim() || current.ref.kind === "preview"}
        onClick={() => perform(() => onShowDetails ? onShowDetails() : module.reserve())}>
        <Info aria-hidden="true" /><span>资源凭证</span><ChevronRight aria-hidden="true" />
      </button>
      <button type="button" className="mm-info-link" aria-label="打开所在位置" disabled={!onRevealLocation}
        onClick={() => perform(() => onRevealLocation ? onRevealLocation() : module.reserve())}>
        <FolderOpen aria-hidden="true" /><span>打开所在位置</span><ChevronRight aria-hidden="true" />
      </button>
      <div className="mm-storage-status"><HardDrive aria-hidden="true" /><span>本机歌单</span></div>
    </section>
  </aside>;
}
