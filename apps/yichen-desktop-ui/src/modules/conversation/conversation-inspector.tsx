import { Activity, Folder, Globe, ListTree, Plus, X } from "lucide-react";
import { type ReactNode, type RefObject, useCallback, useEffect, useId, useLayoutEffect, useState } from "react";
import { ContextMenuLayer } from "../../ui/context-menu-layer.js";
import {
  CONVERSATION_INSPECTOR_MIN_WIDTH as MIN_WIDTH,
  CONVERSATION_INSPECTOR_MAX_WIDTH as MAX_WIDTH,
  type ConversationInspectorPresentation,
} from "../../platform/workbench-presentation-storage.js";

const SPLITTER = 6;
const DEFAULT_WIDTH = 310;
const views = [
  { id: "info", label: "信息", icon: ListTree },
  { id: "timeline", label: "时间线", icon: Activity },
  { id: "files", label: "文件", icon: Folder },
  { id: "browser", label: "浏览器", icon: Globe },
] as const;
export type ConversationInspectorView = (typeof views)[number]["id"];
export type ConversationInspectorRequest = Readonly<{ id: ConversationInspectorView; stamp: number }>;

export function useConversationInspector(root: RefObject<HTMLElement | null>, enabled: boolean,
  reservedWidth: number, compactBelow: number, singleBelow = 0, defaultOpen = true,
  presentation?: Readonly<{
    saved: ConversationInspectorPresentation | null;
    save: (value: ConversationInspectorPresentation) => void;
  }>) {
  const [open, setOpen] = useState(presentation?.saved?.open ?? defaultOpen);
  const [wanted, setWanted] = useState(presentation?.saved?.width ?? DEFAULT_WIDTH);
  const [measured, setMeasured] = useState<number | null>(null);
  const reveal = useCallback(() => setOpen(true), []);
  const conceal = useCallback(() => setOpen(false), []);
  useLayoutEffect(() => {
    const element = root.current;
    if (!enabled || element === null) return;
    let first = true;
    const measure = (width: number) => {
      if (width <= 0) return;
      setMeasured(width);
      if (first && width < compactBelow && presentation?.saved == null) setOpen(false);
      first = false;
    };
    measure(element.clientWidth);
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(([entry]) => { if (entry) measure(entry.contentRect.width); });
    observer.observe(element);
    return () => observer.disconnect();
  }, [root, enabled, compactBelow, presentation?.saved]);
  const max = Math.max(MIN_WIDTH, Math.min(MAX_WIDTH, (measured ?? 1000) - reservedWidth - SPLITTER));
  const width = Math.max(MIN_WIDTH, Math.min(max, wanted));
  function changeOpen(next: boolean) {
    setOpen(next);
    presentation?.save({ open: next, width: wanted });
  }
  function setWidth(next: number) {
    const normalized = Math.round(next);
    setWanted(normalized);
    presentation?.save({ open, width: normalized });
  }
  return {
    open: enabled && open, toggle: () => changeOpen(!open), close: () => changeOpen(false), reveal, conceal,
    compact: measured !== null && measured < compactBelow, single: measured !== null && measured < singleBelow,
    width, max, setWidth,
  };
}

type InspectorLayout = ReturnType<typeof useConversationInspector>;
type PlusAnchor = Readonly<{ element: HTMLButtonElement; x: number; y: number }>;
export function ConversationInspector({ root, layout, visible, optionalTabs = false, timeline = false, onlyView, allowedViews, initialView = "info", render, requestedView, closeButtonRef }: Readonly<{
  root: RefObject<HTMLElement | null>;
  layout: InspectorLayout;
  visible: boolean;
  optionalTabs?: boolean;
  timeline?: boolean;
  onlyView?: ConversationInspectorView;
  allowedViews?: readonly ConversationInspectorView[];
  initialView?: ConversationInspectorView;
  render: (view: ConversationInspectorView) => ReactNode;
  requestedView?: ConversationInspectorRequest;
  closeButtonRef?: RefObject<HTMLButtonElement | null> | undefined;
}>) {
  const [view, setView] = useState<ConversationInspectorView>(initialView);
  const [tabs, setTabs] = useState<ReadonlySet<ConversationInspectorView>>(() => new Set(["info"]));
  const [add, setAdd] = useState<PlusAnchor | null>(null);
  const closeAdd = useCallback(() => setAdd(null), []);
  const bodyId = useId();
  const fixed = (id: ConversationInspectorView) => id === "info" || id === "timeline";
  const enabled = views.filter((item) => onlyView === undefined
    ? (item.id !== "timeline" || timeline) && (allowedViews === undefined || allowedViews.includes(item.id))
    : item.id === onlyView);
  const shown = enabled.filter((item) => !optionalTabs || fixed(item.id) || tabs.has(item.id));
  const hidden = enabled.filter((item) => !fixed(item.id) && !tabs.has(item.id));
  const selectedView = onlyView ?? (view === "timeline" && !timeline ? "info" : view);
  useEffect(() => { if (!visible) closeAdd(); }, [visible, closeAdd]);
  useLayoutEffect(() => {
    if (requestedView === undefined || requestedView.id === "timeline" && !timeline) return;
    setTabs((current) => current.has(requestedView.id) ? current : new Set([...current, requestedView.id]));
    setView(requestedView.id);
  }, [requestedView, timeline]);

  if (!visible) return null;
  return <>
    {!layout.compact ? <div className="unified-conversation__splitter" role="separator" aria-orientation="vertical"
      aria-label="调整会话侧栏宽度" aria-valuemin={MIN_WIDTH} aria-valuemax={layout.max} aria-valuenow={layout.width} tabIndex={0}
      onPointerDown={(event) => { if (event.button === 0) event.currentTarget.setPointerCapture(event.pointerId); }}
      onPointerMove={(event) => {
        if (event.currentTarget.hasPointerCapture(event.pointerId) && root.current) {
          layout.setWidth(Math.max(MIN_WIDTH, Math.min(layout.max, root.current.getBoundingClientRect().right - event.clientX - SPLITTER / 2)));
        }
      }}
      onKeyDown={(event) => {
        if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) return;
        event.preventDefault();
        layout.setWidth(Math.max(MIN_WIDTH, Math.min(layout.max, event.key === "Home" ? MIN_WIDTH : event.key === "End"
          ? layout.max : layout.width + (event.key === "ArrowLeft" ? 16 : -16))));
      }} /> : null}
    <aside className="unified-conversation__inspector" aria-label="会话侧栏">
      <header className="unified-conversation__bar">
        <div className="unified-conversation__tabs" aria-label="侧栏视图">
          {shown.map(({ id, label, icon: Icon }) => <div className="conversation-inspector__tab" key={id}>
            <button type="button" aria-pressed={selectedView === id} aria-controls={bodyId} onClick={() => setView(id)}><Icon size={15} aria-hidden="true" />{label}</button>
            {!optionalTabs || fixed(id) ? null : <button type="button" className="conversation-inspector__close-tab"
              aria-label={`关闭${label}页签`} title={`关闭${label}页签`} onClick={() => {
                setTabs((current) => { const next = new Set(current); next.delete(id); return next; });
                if (view === id) setView("info");
              }}><X size={13} aria-hidden="true" /></button>}
          </div>)}
        </div>
        <div className="conversation-inspector__commands">
          {optionalTabs ? <button type="button" aria-label="添加侧栏页签" title="添加侧栏页签" aria-haspopup="menu"
            aria-expanded={add !== null} disabled={hidden.length === 0} onClick={(event) => {
              const element = event.currentTarget, rect = element.getBoundingClientRect();
              setAdd(add === null ? { element, x: rect.right - 224, y: rect.bottom + 4 } : null);
            }}><Plus size={16} aria-hidden="true" /></button> : null}
          <button ref={closeButtonRef} type="button" title="收起会话侧栏" aria-label="收起会话侧栏" onClick={() => { closeAdd(); layout.close(); }}><X size={16} aria-hidden="true" /></button>
        </div>
      </header>
      <div className="unified-conversation__inspect-body" data-view={selectedView} id={bodyId}>{render(selectedView)}</div>
    </aside>
    {add === null ? null : <ContextMenuLayer keyboardAnchor={add.element} onClose={closeAdd}
      state={{ x: add.x, y: add.y, label: "添加侧栏页签", commands: hidden.map((item) => ({
        commandId: item.id, label: item.label, run: () => { setTabs((current) => new Set([...current, item.id])); setView(item.id); },
      })) }} />}
  </>;
}
