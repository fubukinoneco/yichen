import { ArrowLeft, ArrowRight, FolderOpen, Images, LayoutTemplate, Pencil, Plug, Plus, RotateCw, Trash2 } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import type { KeyboardEvent } from "react";
import { desktopNativeSurfaceLayout, EMBEDDED_NATIVE_PANEL_OVERLAY } from "../../components/browser/browser-window-view.js";
import type { ProjectPage, ProjectPageDraft, ProjectPagePreview, ProjectPageScope, ProjectPageSurfaceState, ProjectPagesView,
  ProjectPluginPagesRuntime } from "../../platform/project-plugin-pages-runtime.js";
import { interactiveErrorCode } from "./interactive-session-state.js";

export const PROJECT_SETTINGS_TAB = "default-settings";

export function useProjectPluginPages(runtime: ProjectPluginPagesRuntime | undefined, scope: ProjectPageScope | null, refresh: number) {
  const key = scope === null ? "" : `${scope.project_id}/${scope.plugin_id}/${scope.expected_revision}`;
  const [row, setRow] = useState<{ key: string; refresh: number; value: ProjectPagesView | null; failed: boolean } | null>(null);
  useEffect(() => {
    if (runtime === undefined || scope === null) return;
    let live = true;
    void runtime.list(scope).then(value => { if (live) setRow({ key, refresh, value, failed: false }); },
      () => { if (live) setRow({ key, refresh, value: null, failed: true }); });
    return () => { live = false; };
  }, [runtime, scope, key, refresh]);
  const current = row?.key === key ? row : null;
  return { value: current?.value ?? null, pending: runtime !== undefined && scope !== null && current?.refresh !== refresh,
    failed: current?.refresh === refresh && current.failed,
    update(value: ProjectPagesView) { if (key !== "") setRow(prev => prev?.key === key && prev.refresh === refresh
      ? { key, refresh, value, failed: false } : prev); } };
}

export function ProjectPluginTabs({ pages, selected, onSelect, id }: Readonly<{
  pages: readonly ProjectPage[]; selected: string; onSelect: (page: string) => void; id: string;
}>) {
  const tabs = [...pages.map(page => page.page_id), PROJECT_SETTINGS_TAB];
  const buttons = useRef(new Map<string, HTMLButtonElement>());
  const selectKeyboard = (event: KeyboardEvent, tab: string) => {
    const current = tabs.indexOf(tab);
    const next = event.key === "Home" ? 0 : event.key === "End" ? tabs.length - 1 :
      event.key === "ArrowLeft" ? (current + tabs.length - 1) % tabs.length :
        event.key === "ArrowRight" ? (current + 1) % tabs.length : -1;
    if (next < 0) return;
    event.preventDefault();
    const page = tabs[next]!;
    onSelect(page);
    buttons.current.get(page)?.focus();
  };
  const tab = (page: string, title: string, fixed = false) => <button key={page} type="button" role="tab"
    id={`${id}-tab-${page}`} aria-controls={`${id}-panel`} aria-selected={selected === page} title={title}
    tabIndex={selected === page ? 0 : -1} className={fixed ? "project-plugin-tabs__fixed" : undefined}
    ref={node => { if (node === null) buttons.current.delete(page); else buttons.current.set(page, node); }}
    onKeyDown={event => selectKeyboard(event, page)} onClick={() => onSelect(page)}>{title}</button>;
  return <div className="project-plugin-tabs" role="tablist" aria-label="项目页面">
    <div className="project-plugin-tabs__pages" role="presentation">{pages.map(page => tab(page.page_id, page.title))}</div>
    {tab(PROJECT_SETTINGS_TAB, "默认设置页", true)}
  </div>;
}

export function ProjectPluginWebPage({ selected, runtime, scope }: Readonly<{
  selected: ProjectPage; runtime: ProjectPluginPagesRuntime; scope: ProjectPageScope;
}>) {
  const surface = useRef<HTMLDivElement>(null);
  const [state, setState] = useState<ProjectPageSurfaceState["state"]>("loading");
  const [attached, setAttached] = useState<string | null>(null);
  const gallery = selected.local_view === "project-media.v1";
  const [connection, setConnection] = useState(0);
  const [issue, setIssue] = useState<string | null>(null);

  useEffect(() => {
    // Never contact a local service just because a ZIP put its tab first.
    if (gallery && connection === 0) return;
    const session = crypto.randomUUID().replaceAll("-", "");
    let disposed = false;
    let unlisten: (() => void) | undefined;
    setState("loading"); setAttached(null); setIssue(null);
    const close = () => { void runtime.close(session).catch(() => undefined); };
    const receive = (message: ProjectPageSurfaceState) => {
      if (disposed || message.session !== session) return;
      setState(previous => previous === "failed" || previous === "ready" && message.state === "loading" ? previous : message.state);
      if (message.state === "failed") close();
    };
    void (async () => {
      try {
        unlisten = await runtime.subscribe(receive);
        if (disposed) { unlisten(); return; }
        const opened = await runtime.open(scope, selected, session);
        if (disposed) { close(); return; }
        receive(opened);
        if (opened.state !== "failed") setAttached(session);
      } catch (error) {
        if (!disposed) {
          setIssue(typeof error === "string" ? error : interactiveErrorCode(error));
          setState("failed"); close();
        }
      }
    })();
    return () => { disposed = true; unlisten?.(); close(); };
  }, [runtime, scope, selected.page_id, selected.revision, gallery, connection]);

  useEffect(() => {
    const node = surface.current;
    if (node === null || attached === null || state === "failed") return;
    const session = attached;
    let alive = true;
    let sending = false;
    let pending: ReturnType<typeof desktopNativeSurfaceLayout> | undefined;
    let previous = "";
    let frame: number | undefined;
    const flush = async () => {
      if (sending) return;
      sending = true;
      try {
        while (alive && pending !== undefined) {
          const layout = pending; pending = undefined;
          await runtime.layout(session, layout.bounds, layout.visible, layout.visibleRegions);
        }
      } catch {
        if (alive) setState("failed");
        void runtime.close(session).catch(() => undefined);
      } finally { sending = false; }
    };
    const schedule = () => {
      if (!alive || frame !== undefined) return;
      frame = requestAnimationFrame(() => {
        frame = undefined;
        const layout = desktopNativeSurfaceLayout(node, true);
        const signature = JSON.stringify(layout);
        if (signature !== previous) { previous = signature; pending = layout; void flush(); }
      });
    };
    const desktop = node.closest<HTMLElement>(".desktop-system");
    const resize = new ResizeObserver(schedule);
    resize.observe(node);
    for (let ancestor = node.parentElement; ancestor !== null; ancestor = ancestor.parentElement) resize.observe(ancestor);
    const mutation = new MutationObserver(schedule);
    if (desktop) mutation.observe(desktop, { attributes: true, subtree: true,
      attributeFilter: ["style", "data-subpage-open", "data-native-surface-blocked", "data-workbench-native-surface-blocked",
        "data-workbench-overlay-open", "data-ui-scale", "data-layout-mode", "data-window-id", "data-window-z"] });
    const overlays = new MutationObserver(records => {
      if (records.some(record => record.type === "attributes" || [...record.addedNodes, ...record.removedNodes].some(node =>
        node instanceof Element && (node.matches(`dialog, ${EMBEDDED_NATIVE_PANEL_OVERLAY}`) ||
          node.querySelector(`dialog, ${EMBEDDED_NATIVE_PANEL_OVERLAY}`) !== null)))) schedule();
    });
    overlays.observe(document.body, { subtree: true, childList: true, attributes: true, attributeFilter: ["open", "data-native-surface-overlay"] });
    mutation.observe(document.documentElement, { attributes: true, attributeFilter: ["data-yichen-notification-visible"] });
    window.addEventListener("resize", schedule);
    document.addEventListener("visibilitychange", schedule);
    document.addEventListener("scroll", schedule, true);
    schedule();
    return () => {
      alive = false;
      if (frame !== undefined) cancelAnimationFrame(frame);
      resize.disconnect(); mutation.disconnect(); overlays.disconnect();
      window.removeEventListener("resize", schedule);
      document.removeEventListener("visibilitychange", schedule);
      document.removeEventListener("scroll", schedule, true);
    };
  }, [runtime, attached, state]);

  if (gallery && (connection === 0 || state === "failed")) {
    const message = issue?.endsWith("project_media_unavailable") ? "未找到与主目录匹配的图库" :
      issue?.endsWith("project_plugin_page_source_unavailable") ? "主目录中没有可用的图库" : "本机图库连接中断";
    return <div className="project-plugin-webpage project-plugin-gallery" aria-label={selected.title}>
      <div>
        <Images size={24} aria-hidden="true" />
        <strong role={state === "failed" ? "alert" : undefined}>{connection === 0 ? "图库管理" : message}</strong>
        <p>请先在绘画工程的主目录运行「图片管理.bat」。</p>
        <button type="button" onClick={() => { setAttached(null); setState("loading"); setConnection(value => value + 1); }}>
          <Plug size={16} aria-hidden="true" />{connection === 0 ? "连接本机图库" : "重新连接"}
        </button>
      </div>
    </div>;
  }
  return <div ref={surface} className="project-plugin-webpage" data-page-state={state} tabIndex={state === "ready" ? 0 : undefined}
    aria-label={selected.title} onFocus={() => {
      if (state === "ready" && attached !== null) void runtime.focus(attached).catch(() => undefined);
    }}>
    {state === "loading" ? <p role="status">正在打开页面</p> : state === "failed" ? <div role="alert">
      <strong>当前页面无法打开</strong><p>其他页面仍可使用。需要运行本机服务的页面，请从该服务的原入口在外部浏览器打开。</p>
    </div> : null}
  </div>;
}

type DraftForm = Readonly<{ id: string | null; title: string; entry: string; assets: string }>;
const emptyDraft: DraftForm = { id: null, title: "", entry: "index.html", assets: "" };
const knownPageError = new Set(["project_plugin_page_invalid", "project_plugin_page_conflict", "project_plugin_management_denied"]);

export function ProjectPluginPageManagement({ runtime, scope, view, reload, update, disabled }: Readonly<{
  runtime: ProjectPluginPagesRuntime; scope: ProjectPageScope; view: ProjectPagesView;
  reload: () => void; update: (value: ProjectPagesView) => void; disabled: boolean;
}>) {
  const [expanded, setExpanded] = useState(false);
  const [draft, setDraft] = useState<DraftForm | null>(null);
  const [preview, setPreview] = useState<ProjectPagePreview | null>(null);
  const [remove, setRemove] = useState<ProjectPage | null>(null);
  const [busy, setBusy] = useState(false);
  const [issue, setIssue] = useState<string | null>(null);
  const [unconfirmed, setUnconfirmed] = useState(false);
  const busyGuard = useRef(false);
  const locked = disabled || busy || unconfirmed;
  const run = (perform: () => Promise<void>, writing = false) => {
    if (locked || busyGuard.current) return;
    busyGuard.current = true; setBusy(true); setIssue(null);
    void perform().catch(cause => {
      const code = interactiveErrorCode(cause).split(".").at(-1) ?? "";
      if (writing && !knownPageError.has(code)) {
        setUnconfirmed(true); setPreview(null); setRemove(null);
        setIssue("未确认页面操作结果。请刷新列表核对，不要重复提交。");
      } else {
        setIssue(code === "project_plugin_page_conflict" ? "页面已变更，请刷新列表后再操作。" : code === "project_plugin_page_invalid" ?
          "文件清单无效。请核对 HTML 入口、相对路径、支持的类型和大小。" : "无法读取或保存页面，请检查所选目录、文件和本机权限。");
      }
    }).finally(() => { busyGuard.current = false; setBusy(false); });
  };
  const draftRequest = (input: DraftForm): ProjectPageDraft => ({ page_id: input.id, title: input.title.trim().normalize("NFC"),
    entry: input.entry.trim(), assets: input.assets.split(/\r?\n/u).map(path => path.trim()).filter(Boolean) });
  const edit = (page: ProjectPage) => {
    setIssue(null); setPreview(null); setRemove(null);
    setDraft({ id: page.page_id, title: page.title, entry: page.entry, assets: page.assets.join("\n") });
  };
  const move = (index: number, delta: -1 | 1) => {
    const order = view.pages.map(page => page.page_id);
    const other = order[index + delta];
    const current = order[index];
    if (other === undefined || current === undefined) return;
    order[index] = other; order[index + delta] = current;
    run(async () => update(await runtime.reorder(scope, view.pagesRevision, order)), true);
  };

  return <section className="project-plugin-pages-settings" aria-label="自制页面">
    <div className="interactive-plugins__toolbar">
      <button type="button" aria-expanded={expanded} onClick={() => setExpanded(value => !value)}>
        <LayoutTemplate size={16} aria-hidden="true" />管理页面</button>
      {expanded ? <button type="button" aria-label="刷新页面列表" title="刷新页面列表" disabled={busy}
        onClick={() => { setIssue(null); setUnconfirmed(false); setPreview(null); setRemove(null); reload(); }}>
        <RotateCw size={15} aria-hidden="true" /></button> : null}
    </div>
    {expanded ? <>
      {issue === null ? null : <p role="alert">{issue}</p>}
      <ul className="project-plugin-pages-settings__list">{view.pages.map((page, index) => <li key={page.page_id}>
        <span className="project-plugin-pages-settings__page-name" title={page.title}>{page.title}</span>
        <div className="project-plugin-pages-settings__row-actions">
          <button type="button" aria-label={`${page.title} 左移`} title="左移" disabled={locked || index === 0} onClick={() => move(index, -1)}><ArrowLeft size={15} aria-hidden="true" /></button>
          <button type="button" aria-label={`${page.title} 右移`} title="右移" disabled={locked || index === view.pages.length - 1} onClick={() => move(index, 1)}><ArrowRight size={15} aria-hidden="true" /></button>
          <button type="button" aria-label={`替换 ${page.title}`} title="替换页面" disabled={locked} onClick={() => edit(page)}><Pencil size={15} aria-hidden="true" /></button>
          <button type="button" aria-label={`移除 ${page.title}`} title="移除页面" disabled={locked} onClick={() => { setDraft(null); setPreview(null); setRemove(page); }}><Trash2 size={15} aria-hidden="true" /></button>
        </div>
      </li>)}<li><span>默认设置页</span><span className="project-plugin-pages-settings__fixed">固定</span></li></ul>
      {draft === null && remove === null ? <div className="interactive-plugins__actions">
        <button type="button" disabled={locked || view.pages.length >= 8} onClick={() => { setIssue(null); setDraft(emptyDraft); }}><Plus size={16} aria-hidden="true" />添加页面</button>
      </div> : null}
      {draft !== null && preview === null ? <form className="project-plugin-pages-settings__editor" onSubmit={event => {
        event.preventDefault();
        run(async () => setPreview(await runtime.preview(scope, view.pagesRevision, draftRequest(draft))));
      }}>
        <label className="interactive-dialog-field">页签名称<input value={draft.title} maxLength={80} required disabled={locked}
          onChange={event => setDraft({ ...draft, title: event.target.value })} /></label>
        <label className="interactive-dialog-field">HTML 入口<input value={draft.entry} maxLength={160} required disabled={locked}
          onChange={event => setDraft({ ...draft, entry: event.target.value })} /></label>
        <label className="interactive-dialog-field">附带资源（相对路径，每行一项）<textarea rows={3} value={draft.assets} maxLength={3800} disabled={locked}
          onChange={event => setDraft({ ...draft, assets: event.target.value })} /></label>
        <div className="interactive-plugins__actions"><button type="submit" disabled={locked || draft.title.trim() === "" || draft.entry.trim() === ""}>
          <FolderOpen size={15} aria-hidden="true" />选择源文件夹</button>
          <button type="button" disabled={busy} onClick={() => setDraft(null)}>取消</button></div>
      </form> : null}
      {preview !== null ? <div className="project-plugin-pages-settings__editor" aria-label="确认页面文件">
        <strong>{preview.title}</strong>
        <ul className="project-plugin-pages-settings__list">{preview.files.map(file => <li key={file.path}>
          <span className="project-plugin-pages-settings__page-name">{file.path}</span><span>{file.size_bytes.toLocaleString()} B</span>
        </li>)}</ul>
        <div className="interactive-plugins__actions"><button type="button" disabled={locked} onClick={() => run(async () => {
          update(await runtime.commit(scope, view.pagesRevision, preview.preview_ref)); setPreview(null); setDraft(null);
        }, true)}>{draft?.id === null ? "安装页面" : "保存页面"}</button>
        <button type="button" disabled={busy} onClick={() => setPreview(null)}>返回编辑</button></div>
      </div> : null}
      {remove !== null ? <div className="project-plugin-pages-settings__editor" aria-label="确认移除">
        <p>移除「{remove.title}」？源文件不会删除。</p>
        <div className="interactive-plugins__actions"><button type="button" disabled={locked} onClick={() => run(async () => {
          update(await runtime.remove(scope, view.pagesRevision, remove.page_id)); setRemove(null);
        }, true)}>确认移除</button><button type="button" disabled={busy} onClick={() => setRemove(null)}>取消</button></div>
      </div> : null}
    </> : null}
  </section>;
}
