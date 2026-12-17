import {
  ChevronLeft,
  ChevronRight,
  Monitor,
  Plus,
  Presentation,
  Settings2,
} from "lucide-react";
import {
  type PointerEvent,
  type ReactNode,
  useCallback,
  useId,
  useLayoutEffect,
  useRef,
  useState,
} from "react";

import type { WorkspaceListResult } from "../../../../.tmp/yichen-contracts/index.js";
import { effectAttributes } from "../design/effects.js";
import { InteractiveWorkbenchActivity } from "../modules/conversation/interactive-workbench.js";
export {
  InteractiveWorkbenchPage as ConversationWorkbench,
  InteractiveWorkbenchSidebar as ConversationWorkbenchSidebar,
} from "../modules/conversation/interactive-workbench.js";

export function DesktopTopbar({
  children,
  displayName,
  modeLabel,
  glance,
  editing,
  workbenchOpen,
  contentPageOpen,
  workspaces,
  workspaceBusy,
  workspaceSwitchAvailable,
  workspaceFeedbackId,
  describeWorkspace,
  onSelectWorkspace,
  onManageWorkspaces,
  onOpenWorkbench,
  designWindow,
}: Readonly<{
  children: ReactNode;
  displayName: string;
  modeLabel: string;
  glance: ReactNode;
  editing: boolean;
  workbenchOpen: boolean;
  contentPageOpen: boolean;
  workspaces: WorkspaceListResult;
  workspaceBusy: boolean;
  workspaceSwitchAvailable: boolean;
  workspaceFeedbackId?: string | undefined;
  describeWorkspace: (workspace: WorkspaceListResult["entries"][number]) => string;
  onSelectWorkspace: (workspaceId: string) => Promise<void>;
  onManageWorkspaces: () => void;
  onOpenWorkbench: () => void;
  designWindow?: Readonly<{ visible: boolean; minimized: boolean; toggle: () => void }> | undefined;
}>) {
  const currentWorkspace = workspaces.entries.find(
    (workspace) => workspace.workspace_id === workspaces.active_workspace_id,
  ) ?? workspaces.entries.find((workspace) => workspace.is_current);

  return (
    <header
      className="next-topbar"
      data-editing={editing}
      data-workbench={workbenchOpen}
      data-content-page={contentPageOpen}
    >
      {editing ? (
        <div className="next-edit-label">
          <Settings2 size={16} aria-hidden="true" />
          编辑布局
        </div>
      ) : (
        <>
          <div className="next-identity native-identity">
            <strong title={`${displayName} · ${modeLabel}`}>{displayName}</strong>
            {glance}
          </div>
          <div className="next-workspace">
            <Monitor size={16} aria-hidden="true" />
            <select
              aria-label="当前工作区"
              aria-describedby={workspaceFeedbackId}
              aria-busy={workspaceBusy}
              title={currentWorkspace === undefined
                ? undefined
                : `${currentWorkspace.display_name} · ${describeWorkspace(currentWorkspace)}`}
              value={currentWorkspace?.workspace_id ?? ""}
              disabled={workspaceBusy || !workspaceSwitchAvailable}
              onChange={(event) => {
                const requested = workspaces.entries.find(
                  (workspace) => workspace.workspace_id === event.currentTarget.value,
                );
                if (requested !== undefined && requested.connection_state !== "membership_required") {
                  void onSelectWorkspace(requested.workspace_id);
                }
              }}
            >
              {currentWorkspace === undefined ? (
                <option value="" disabled>暂无当前工作区</option>
              ) : null}
              {workspaces.entries.map((workspace) => (
                <option
                  key={workspace.workspace_id}
                  value={workspace.workspace_id}
                  disabled={workspace.connection_state === "membership_required"}
                >
                  {workspace.display_name}
                  {workspace.workspace_id === currentWorkspace?.workspace_id
                    ? ""
                    : ` · ${describeWorkspace(workspace)}`}
                </option>
              ))}
            </select>
            <button
              type="button"
              aria-label="管理工作区"
              title="管理工作区"
              onClick={onManageWorkspaces}
              {...effectAttributes("press_feedback")}
            >
              <Plus size={16} aria-hidden="true" />
            </button>
          </div>
          <button
            type="button"
            className="next-workbench-tab"
            aria-pressed={workbenchOpen}
            onClick={onOpenWorkbench}
            {...effectAttributes("press_feedback")}
          >
            对话工作台<InteractiveWorkbenchActivity />
          </button>
          {designWindow && <button type="button" className="design-entry"
            title={designWindow.minimized ? "还原设计窗口" : "设计窗口"} aria-label="设计窗口"
            aria-pressed={designWindow.visible} data-minimized={designWindow.minimized}
            onClick={designWindow.toggle} {...effectAttributes("press_feedback")}>
            <Presentation size={15} aria-hidden="true" /><span>设计窗口</span>
          </button>}
        </>
      )}
      {children}
    </header>
  );
}

export function DesktopTaskPager({
  children,
  kind,
  label,
}: Readonly<{
  children: ReactNode;
  kind: "desktops" | "background";
  label: string;
}>) {
  const viewport = useRef<HTMLDivElement>(null);
  const id = useId();
  const [edges, setEdges] = useState({ start: true, end: true });
  const drag = useRef<{ id: number; x: number; scroll: number; scale: number; captured: boolean } | null>(null);
  const suppressClick = useRef(false);
  const desktop = kind === "desktops";
  const updateEdges = useCallback(() => {
    const element = viewport.current;
    if (element === null) return;
    const start = element.scrollLeft <= 1;
    const end = element.scrollLeft + element.clientWidth >= element.scrollWidth - 1;
    setEdges((current) => current.start === start && current.end === end
      ? current
      : { start, end });
  }, []);

  useLayoutEffect(() => {
    const element = viewport.current;
    const view = element?.ownerDocument.defaultView;
    if (element === null || view == null) return;
    let frame: number | null = null;
    let previousSelected: Element | null = null;
    let previousWidth = -1;
    const measure = () => {
      frame = null;
      const selected = element.querySelector('[aria-selected="true"]');
      if (selected !== null && (selected !== previousSelected || element.clientWidth !== previousWidth)) {
        const track = element.getBoundingClientRect();
        const item = selected.getBoundingClientRect();
        // Viewport rects include UI zoom; scrollLeft is in local CSS pixels.
        const scale = element.offsetWidth > 0 ? track.width / element.offsetWidth : 0;
        if (scale > 0 && item.left < track.left) {
          element.scrollLeft -= (track.left - item.left) / scale;
        } else if (scale > 0 && item.right > track.right) {
          element.scrollLeft += (item.right - track.right) / scale;
        }
      }
      previousSelected = selected;
      previousWidth = element.clientWidth;
      updateEdges();
    };
    const schedule = () => {
      if (typeof view.requestAnimationFrame !== "function") measure();
      else if (frame === null) frame = view.requestAnimationFrame(measure);
    };
    // Window dragging and background module renders do not change the pager.
    const resize = typeof view.ResizeObserver === "undefined" ? null : new view.ResizeObserver(schedule);
    const mutations = new view.MutationObserver(schedule);
    resize?.observe(element);
    mutations.observe(element, {
      childList: true,
      subtree: true,
      characterData: true,
      attributes: true,
      attributeFilter: ["aria-selected"],
    });
    measure();
    return () => {
      resize?.disconnect();
      mutations.disconnect();
      if (frame !== null) view.cancelAnimationFrame(frame);
    };
  }, [updateEdges]);

  function page(direction: -1 | 1) {
    const element = viewport.current;
    if (element === null) return;
    const gap = Number.parseFloat(window.getComputedStyle(element).columnGap) || 0;
    const stride = Math.max(1, (element.querySelector("button")?.offsetWidth ?? 32) + gap);
    const visible = Math.max(1, Math.floor(element.clientWidth / stride));
    element.scrollBy({ left: direction * visible * stride, behavior: "instant" });
    updateEdges();
  }

  function beginDrag(event: PointerEvent<HTMLDivElement>) {
    suppressClick.current = false;
    if (!desktop || event.pointerType !== "mouse" || event.button !== 0 || !event.isPrimary) return;
    const element = event.currentTarget;
    if (element.scrollWidth <= element.clientWidth || element.offsetWidth === 0) return;
    drag.current = { id: event.pointerId, x: event.clientX, scroll: element.scrollLeft,
      scale: element.getBoundingClientRect().width / element.offsetWidth, captured: false };
  }

  function continueDrag(event: PointerEvent<HTMLDivElement>) {
    const pointer = drag.current;
    if (pointer?.id !== event.pointerId || pointer.scale <= 0) return;
    const element = event.currentTarget;
    const delta = (event.clientX - pointer.x) / pointer.scale;
    if (!pointer.captured) {
      if (Math.abs(delta) < 5) return;
      try { element.setPointerCapture(event.pointerId); } catch { drag.current = null; return; }
      pointer.captured = true;
      suppressClick.current = true;
    }
    element.scrollLeft = pointer.scroll - delta;
  }

  function endDrag(event: PointerEvent<HTMLDivElement>) {
    if (drag.current?.id === event.pointerId) drag.current = null;
    if (event.currentTarget.hasPointerCapture(event.pointerId)) event.currentTarget.releasePointerCapture(event.pointerId);
  }

  return (
    <div className={`next-task-pager ${desktop ? "next-desktop-pager" : "next-hidden-pager"}`}>
      <button
        type="button"
        className="next-page-arrow"
        title={`${label}上一页`}
        aria-label={`${label}上一页`}
        aria-controls={id}
        disabled={edges.start}
        onClick={() => page(-1)}
      >
        <ChevronLeft size={14} aria-hidden="true" />
      </button>
      <div
        ref={viewport}
        id={id}
        className={desktop ? "desktop-tabs" : "desktop-hidden-window-area"}
        role={desktop ? "tablist" : "toolbar"}
        aria-label={label}
        onScroll={updateEdges}
        onPointerDown={desktop ? beginDrag : undefined}
        onPointerMove={desktop ? continueDrag : undefined}
        onPointerUp={desktop ? endDrag : undefined}
        onPointerCancel={desktop ? endDrag : undefined}
        onLostPointerCapture={desktop ? endDrag : undefined}
        onPointerLeave={desktop ? (event) => { if (!drag.current?.captured) endDrag(event); } : undefined}
        onClickCapture={desktop ? (event) => {
          if (!suppressClick.current || event.detail === 0) return;
          suppressClick.current = false;
          event.preventDefault();
          event.stopPropagation();
        } : undefined}
      >
        {children}
      </div>
      <button
        type="button"
        className="next-page-arrow"
        title={`${label}下一页`}
        aria-label={`${label}下一页`}
        aria-controls={id}
        disabled={edges.end}
        onClick={() => page(1)}
      >
        <ChevronRight size={14} aria-hidden="true" />
      </button>
    </div>
  );
}

