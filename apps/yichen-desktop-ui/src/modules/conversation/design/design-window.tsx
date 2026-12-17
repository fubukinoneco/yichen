import {
  Check, ChevronDown, FilePlus2, Files, FileText, Fullscreen, Images, Maximize2, MessageSquare,
  Minimize2, Monitor, PanelRight, Presentation, RefreshCw, Save, type LucideIcon,
} from "lucide-react";
import {
  useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState,
} from "react";
import { createComponentPresentationPort } from "../../../components/component-presentation-port.js";
import { INTERACTIVE_TITLE_LIMIT, validInteractiveTitle } from "../../../platform/interactive-conversation-runtime.js";
import {
  type DesignEntry, type DesignFormat, type DesignRuntime, interactiveDesignRuntime,
} from "../../../platform/interactive-design-runtime.js";
import type { DesignWritingPreview } from "../../../platform/interactive-items.js";
import { DesignCanvas, DesignWritingCanvas } from "./design-canvas.js";
import { DesignChat } from "./design-chat.js";
import { type DesignCopyFormat, designCopyFailure, exportDesignCopy } from "./design-export.js";
import { DesignMaterialLibrary, useDesignMaterials } from "./design-materials.js";
import { DesignSettingsButton, DesignSettingsDialog, DesignTemplatePicker } from "./design-settings.js";
import { useDesignSettings } from "./use-design-settings.js";
import { designId, useDesignFiles } from "./use-design-files.js";

type Props = Readonly<{
  active: boolean;
  appFullscreen: boolean;
  workspaceId: string;
  refreshRevision: number;
  runtime?: DesignRuntime;
}>;
type DisplayMode = "display" | "document";
type Popup = "files" | "new" | "save" | "materials" | null;
type FileHost = ReturnType<typeof useDesignFiles>;
const kinds: Record<DesignFormat, { label: string; icon: LucideIcon }> = {
  chat: { label: "长文", icon: MessageSquare },
  docx: { label: "DOCX", icon: FileText },
  pptx: { label: "PPT", icon: Presentation },
};

function Tool({ label, icon: Icon, disabled, pressed, text, onClick }: Readonly<{
  label: string; icon: LucideIcon; disabled?: boolean; pressed?: boolean; text?: string; onClick: () => void;
}>) {
  return <button type="button" className="design-tool" title={label} aria-label={label}
    aria-pressed={pressed} disabled={disabled} onClick={onClick}>
    <Icon size={16} aria-hidden="true" />{text && <span>{text}</span>}
  </button>;
}

function NewDesign({ host, done }: Readonly<{ host: FileHost; done: () => void }>) {
  const [name, setName] = useState("");
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => { input.current?.focus(); }, []);
  return <form className="design-create" onSubmit={event => {
    event.preventDefault();
    if (validInteractiveTitle(name) && !host.busy) void host.create(name).then(ok => { if (ok) done(); });
  }}>
    <label>设计名称<input ref={input} value={name} maxLength={INTERACTIVE_TITLE_LIMIT} disabled={host.busy}
      placeholder="例如：春季阅读课" onChange={event => setName(event.currentTarget.value)} /></label>
    <button type="submit" disabled={host.busy || !validInteractiveTitle(name)}>新建设计</button>
  </form>;
}

function DesignLibrary({ host, done, onSelect }: Readonly<{ host: FileHost; done: () => void; onSelect: () => void }>) {
  const choose = (entry: DesignEntry, id?: string) => {
    onSelect();
    void host.open(entry, id).then(ok => { if (ok) done(); });
  };
  return <div className="design-library">
    <div className="design-library__header"><strong>设计文件</strong>
      <Tool label="刷新列表" icon={RefreshCw} disabled={host.busy} onClick={() => void host.list()} />
    </div>
    <div className="design-library__list">
      {host.entries.map(entry => {
        const selected = host.current && designId(host.current.entry) === designId(entry);
        return <section key={designId(entry)}>
          <button type="button" className="design-library__title" aria-pressed={!!selected}
            onClick={() => choose(entry)} disabled={host.busy}>
            <MessageSquare size={15} aria-hidden="true" /><strong>{entry.session.title}</strong>
            <small>{entry.files.length} 份</small>
          </button>
          {entry.files.map(file => {
            const kind = kinds[file.format];
            const active = selected && file.file_id === entry.active_file_id;
            return <button type="button" key={file.file_id} className="design-library__file"
              aria-pressed={!!active} disabled={host.busy} onClick={() => choose(entry, active ? undefined : file.file_id)}>
              <kind.icon size={15} aria-hidden="true" /><span>{file.title}</span><small>{kind.label}</small>
              {active && <Check size={14} aria-hidden="true" />}
            </button>;
          })}
        </section>;
      })}
      {!host.busy && host.entries.length === 0 && <p>暂无设计文件</p>}
      {host.cursor && <button type="button" className="design-library__more" disabled={host.busy}
        onClick={() => void host.list(true)}><ChevronDown size={15} aria-hidden="true" />更早的设计</button>}
    </div>
  </div>;
}

function useDesignPresentation(active: boolean, error: (value: string) => void) {
  const root = useRef<HTMLDivElement>(null);
  const activeFrame = useRef<HTMLElement | null>(null);
  const [fullscreen, setFullscreen] = useState<DisplayMode | null>(null);
  // The desktop frame owns app maximization; this port only enters display fullscreen.
  const presentation = useMemo(() => createComponentPresentationPort({
    hostKind: "window", appContentFullscreen: false,
    setAppContentFullscreen: async () => {},
  }, () => root.current?.closest<HTMLElement>(".desktop-window") ?? null), []);
  const entering = useRef(false);
  const change = useCallback(async (next: DisplayMode | null) => {
    const frame = activeFrame.current;
    if (entering.current || frame === null) return;
    entering.current = true;
    try {
      await presentation.setDisplayFullscreen(next !== null);
      if (activeFrame.current === frame) {
        setFullscreen(presentation.isDisplayFullscreen() ? next : null);
      } else if (frame.ownerDocument.fullscreenElement === frame) {
        await frame.ownerDocument.exitFullscreen();
      }
    } catch {
      if (activeFrame.current === frame) error("未能切换全屏，当前视图已保留。");
    } finally {
      entering.current = false;
    }
  }, [presentation, error]);
  useLayoutEffect(() => {
    if (!active || !presentation.isDisplayFullscreen()) setFullscreen(null);
    const frame = active ? root.current?.closest<HTMLElement>(".desktop-window") : null;
    if (!frame) return;
    activeFrame.current = frame;
    const unsubscribe = presentation.subscribeDisplayFullscreen(() => {
      if (!presentation.isDisplayFullscreen()) setFullscreen(null);
    });
    return () => {
      activeFrame.current = null;
      unsubscribe();
      if (frame.ownerDocument.fullscreenElement === frame) {
        void frame.ownerDocument.exitFullscreen().catch(() => undefined);
      }
    };
  }, [active, presentation]);
  return { root, fullscreen, change };
}

export function DesignWindow({
  active: visible, appFullscreen, workspaceId, refreshRevision, runtime = interactiveDesignRuntime,
}: Props) {
  const host = useDesignFiles(runtime, visible);
  const [popup, setPopup] = useState<Popup>(null);
  const [notice, setNotice] = useState("");
  const [saving, setSaving] = useState(false);
  const [retry, setRetry] = useState<"reading" | "finished" | null>(null);
  const { root, fullscreen, change } = useDesignPresentation(visible, setNotice);
  const mode = fullscreen ?? (appFullscreen ? "app" : "window");
  const [floating, setFloating] = useState(false);
  const settings = useDesignSettings(visible, workspaceId);
  const [share, setShare] = useState<number>(settings.view.right_width_percent);
  useLayoutEffect(() => setShare(settings.view.right_width_percent), [settings.view.right_width_percent, workspaceId]);
  const content = useRef<HTMLDivElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  const presenting = mode === "document";
  const display = mode === "display";
  const file = host.current?.file;
  const activeTitle = host.current?.entry.session.title;
  const busy = host.busy || saving;
  const session = host.current?.entry.session;
  const materials = useDesignMaterials(session, visible && !host.error, file);
  const scope = JSON.stringify([workspaceId, session?.project_id, session?.session.conversation_id, session?.owner_epoch,
    host.chat.session?.session.conversation_id, host.chat.session?.owner_epoch, host.chat.surfaceRevision]);
  const active = visible && (!host.busy || host.operation === "list") && !host.error;
  const [writing, setWriting] = useState<{ scope: string; page: DesignWritingPreview } | null>(null);
  const dismissed = useRef<string | null>(null);
  const preview = active && !host.chat.open && writing?.scope === scope ? writing.page : null;
  const format = file?.format ?? preview?.format;
  const receivePage = useCallback((page: DesignWritingPreview | null | undefined) => {
    if (page === null && dismissed.current === scope) dismissed.current = null;
    if (!page) {
      setWriting(old => old?.scope === scope ? null : old);
    } else if (dismissed.current !== scope) {
      setWriting(old => {
        const last = old?.scope === scope ? old.page : null;
        return last && last.format === page.format && last.title === page.title && last.page_number === page.page_number &&
          last.page_title === page.page_title && last.body === page.body ? old : { scope, page };
      });
      setPopup(old => old === "save" ? null : old);
    }
  }, [scope]);
  const chooseFile = () => {
    // Do not cover a file the user just chose with later fragments of the same edit.
    if (preview) dismissed.current = scope;
    setWriting(null);
  };
  const closePopup = () => setPopup(null);
  useEffect(() => { if (!host.error) setRetry(null); }, [host.error]);
  const lastRefreshRevision = useRef(refreshRevision);
  useEffect(() => {
    if (lastRefreshRevision.current === refreshRevision) return;
    lastRefreshRevision.current = refreshRevision;
    if (!visible) return;
    if (host.current) void host.refresh();
    else void host.list();
  }, [refreshRevision, visible, host.current, host.refresh, host.list]);
  const retryRead = async () => {
    if (retry === "reading" || busy) return;
    setRetry("reading");
    if (host.current) await host.refresh();
    else await host.list();
    setRetry("finished");
  };
  const toggle = (name: Popup) => {
    setPopup(popup === name ? null : name);
    if (name === "files" && popup !== name && !host.busy) void host.list();
    if (name === "materials" && popup !== name) void materials.change("list");
  };
  useEffect(() => {
    if (!popup) return;
    const dismiss = (event: PointerEvent) => {
      if (event.target instanceof Element && !menu.current?.contains(event.target) &&
          !event.target.closest(".design-window__library-tools")) setPopup(null);
    };
    document.addEventListener("pointerdown", dismiss, true);
    return () => document.removeEventListener("pointerdown", dismiss, true);
  }, [popup]);
  useEffect(() => {
    if (!visible) setPopup(null);
    if (!visible || !presenting) setFloating(false);
  }, [visible, presenting]);
  useEffect(() => {
    if (!notice) return;
    const clear = window.setTimeout(() => setNotice(""), 4000);
    return () => window.clearTimeout(clear);
  }, [notice]);
  const save = async (format: DesignCopyFormat) => {
    if (!file || busy || preview || host.error) return;
    closePopup();
    setSaving(true);
    try {
      const result = await exportDesignCopy(file, format, materials.port?.read);
      if (result === "saved") setNotice("已另存副本");
    } catch (cause) {
      setNotice(designCopyFailure(cause));
    } finally {
      setSaving(false);
    }
  };
  const changeShare = (value: number) => setShare(Math.min(54, Math.max(20, Math.round(value))));
  const controls = <div className="design-window__float-tools">
    <Tool icon={floating ? PanelRight : MessageSquare} label={floating ? "收起设计对话" : "打开悬浮对话"}
      pressed={floating} onClick={() => setFloating(!floating)} />
    <Tool icon={Maximize2} label="退出文档全屏" onClick={() => void change(null)} />
  </div>;
  return <div ref={root} className="design-window"
    inert={!visible} data-mode={mode} data-floating={floating}
    onContextMenu={event => event.stopPropagation()}
    onKeyDown={event => {
      if (event.key !== "Escape" || event.defaultPrevented || settings.dialogOpen) return;
      if (popup) closePopup();
      else if (presenting && floating) setFloating(false);
      else if (fullscreen !== null) void change(null);
      else return;
      event.preventDefault();
      event.stopPropagation();
    }}>
    <DesignSettingsDialog controller={settings} />
    <header className="design-window__bar" hidden={presenting}>
      <div className="design-window__library-tools">
        <Tool label="文件列表" icon={Files} text="文件" pressed={popup === "files"} disabled={busy}
          onClick={() => toggle("files")} />
        <Tool label="新建设计" icon={FilePlus2} pressed={popup === "new"} disabled={busy}
          onClick={() => toggle("new")} />
        <Tool label="课件素材" icon={Images} pressed={popup === "materials"} disabled={!session || !active || busy}
          onClick={() => toggle("materials")} />
        <Tool label="另存为" icon={Save} text="另存为" disabled={!file || busy || !!host.error || !!preview}
          onClick={() => { if (file?.format === "chat") toggle("save"); else if (file) void save(file.format); }} />
        <DesignSettingsButton controller={settings} onOpen={closePopup} />
      </div>
      <div className="design-window__name" title={file ? activeTitle + " / " + file.title : activeTitle}>
        <strong>{file?.title || preview?.title || activeTitle || "设计窗口"}</strong>
        {format && <small>{kinds[format].label}</small>}
        {file && !preview && !host.error && <span aria-label="已自动保存" title="已自动保存"><Check size={14} aria-hidden="true" /></span>}
      </div>
      <div className="design-window__controls">
        <Tool label={display ? "退出显示器全屏" : "显示器全屏"} icon={display ? Minimize2 : Monitor}
          pressed={display} onClick={() => void change(display ? null : "display")} />
        <Tool label="文档全屏" icon={Fullscreen} disabled={!file} onClick={() => void change("document")} />
      </div>
    </header>
    {popup && !presenting && <div className="design-window__popup" ref={menu}>
      {popup === "files" ? <DesignLibrary host={host} done={closePopup} onSelect={chooseFile} /> :
        popup === "new" ? <NewDesign host={host} done={closePopup} /> :
        popup === "materials" ? <DesignMaterialLibrary videos={materials} /> :
        <div className="design-window__save">
          <button type="button" disabled={busy} onClick={() => void save("html")}>离线网页 (.html)</button>
          <button type="button" disabled={busy} onClick={() => void save("md")}>Markdown 源文 (.md)</button>
        </div>}
    </div>}
    {(host.error || notice) && <div className="design-window__notice" role="status">
      <span>{host.error ? retry === "reading" ? "正在读取稿件…" :
        (retry === "finished" ? "刷新失败：" : "") + host.error : notice}</span>
      {host.error && <Tool label="刷新文件" icon={RefreshCw} disabled={busy || retry === "reading"}
        onClick={() => void retryRead()} />}
    </div>}
    <div className="design-window__area" data-open={!!host.current} style={{ gridTemplateColumns:
      host.current && !presenting ? "minmax(0, 1fr) 5px clamp(292px, " + share + "%, 54%)" : "minmax(0, 1fr)" }}>
      {host.current ? <>
        <div className="design-window__paper" data-has-file={!!file}>
          <div className="design-window__saved" inert={!!preview}>
            {file ? <DesignCanvas file={file} page={host.page} onPageChange={host.turnPage}
              presenting={presenting} contentRef={content} presentationControls={presenting && !preview ? controls : null}
              defaultZoom={settings.view.default_zoom_percent} media={materials.media} /> :
              <div className="design-empty"><Files size={35} strokeWidth={1.4} aria-hidden="true" />
                <strong>{activeTitle}</strong><span>暂无文档</span></div>}
          </div>
          {preview && <DesignWritingCanvas key={scope} preview={preview} format={preview.format ?? format ?? "chat"}
            presenting={presenting} controls={controls} onDismiss={file ? chooseFile : undefined} />}
        </div>
        <div className="design-window__divider" role="separator" aria-label="调整设计对话宽度" aria-orientation="vertical"
          tabIndex={presenting ? -1 : 0} aria-valuenow={share} aria-valuemin={20} aria-valuemax={54}
          onPointerDown={event => { if (event.button === 0) event.currentTarget.setPointerCapture(event.pointerId); }}
          onPointerMove={event => {
            if (!event.currentTarget.hasPointerCapture(event.pointerId)) return;
            const area = event.currentTarget.parentElement?.getBoundingClientRect();
            if (area?.width) changeShare((area.right - event.clientX) / area.width * 100);
          }}
          onDoubleClick={() => setShare(settings.view.right_width_percent)}
          onKeyDown={event => {
            if (event.key === "ArrowLeft" || event.key === "ArrowRight") {
              event.preventDefault();
              changeShare(share + (event.key === "ArrowLeft" ? 2 : -2));
            }
          }} />
        <aside className="design-window__chat" hidden={presenting && !floating}>
          <DesignChat session={host.current.entry.session} workspaceId={workspaceId}
            onCollapse={presenting ? () => setFloating(false) : undefined}
            directory={host.chat} modelOptions={<DesignTemplatePicker controller={settings} />}
            designSendBlocked={settings.sendBlocked} holdDesignTemplate={settings.holdTemplate}
            active={active && (!presenting || floating)} onChange={host.refresh} onPreview={receivePage} />
        </aside>
      </> : <div className="design-empty">
        {host.operation === "list" ? <span role="status">正在读取设计文件</span> : <>
          <Presentation size={34} strokeWidth={1.5} aria-hidden="true" /><strong>设计窗口</strong>
          {popup !== "new" && <NewDesign host={host} done={closePopup} />}
        </>}
      </div>}
    </div>
  </div>;
}
