import { Maximize2, MessageSquareText, Minimize2, X } from "lucide-react";
import {
  type CSSProperties,
  type PointerEvent as ReactPointerEvent,
  useEffect,
  useRef,
  useState,
} from "react";

import type {
  ActivityContextEnvelope,
  RuntimeModeStatus,
  WorkspacePageDeclaration,
} from "../../../../.tmp/yichen-contracts/index.js";
import {
  AI_FLOATING_MIN_HEIGHT,
  AI_FLOATING_MIN_WIDTH,
} from "../ai/ai-floating-state.js";
import { effectAttributes } from "../design/effects.js";
import { ConversationPageContext } from "../modules/conversation/conversation-contacts-resize.js";
import type { AuthenticatedServerRuntimeBundle } from "../platform/authenticated-server-runtime-bundle.js";
import {
  type ResizeDirection,
  resizeDirections,
  resizeRect,
} from "../windows/window-interaction.js";
import type { WindowRect } from "../windows/window-state.js";
import type { AiConversationBindings } from "./ai-floating-layer.js";
import { ConversationWindowSurface } from "./conversation-window-surface.js";

type PointerInteraction = Readonly<{
  kind: "move" | "resize";
  direction: ResizeDirection | null;
  pointerId: number;
  startX: number;
  startY: number;
  startRect: WindowRect;
}>;

type ConversationCollapseSurface = Pick<
  ActivityContextEnvelope["projection"]["surface"],
  "kind" | "surface_id"
>;

export type ConversationCollapseState = Readonly<{
  surfaceKey: string;
  collapsed: boolean;
  expanded: boolean;
}>;

function conversationCollapseSurfaceKey(
  surface: ConversationCollapseSurface,
): string {
  return `${surface.kind}:${surface.surface_id}`;
}

export function createConversationCollapseState(
  surface: ConversationCollapseSurface,
  collapsed = surface.kind === "full_page",
): ConversationCollapseState {
  return {
    surfaceKey: conversationCollapseSurfaceKey(surface),
    collapsed,
    expanded: false,
  };
}

export function reconcileConversationCollapseState(
  state: ConversationCollapseState,
  surface: ConversationCollapseSurface,
): ConversationCollapseState {
  const nextSurfaceKey = conversationCollapseSurfaceKey(surface);
  if (state.surfaceKey === nextSurfaceKey) return state;
  return createConversationCollapseState(surface);
}

export type ConversationFloatingLayerProps = Readonly<{
  active?: boolean;
  activityContext: ActivityContextEnvelope;
  aiConversation: AiConversationBindings;
  modeStatus: RuntimeModeStatus;
  serverRuntimes: AuthenticatedServerRuntimeBundle;
  visualStyle?: CSSProperties | undefined;
  windowOpacity?: number | undefined;
  workspacePage: WorkspacePageDeclaration;
}>;

export function ConversationFloatingLayer({
  active = true,
  activityContext,
  aiConversation,
  modeStatus,
  serverRuntimes,
  visualStyle,
  windowOpacity = 1,
  workspacePage,
}: ConversationFloatingLayerProps) {
  const layerRef = useRef<HTMLDivElement>(null);
  const interaction = useRef<PointerInteraction | null>(null);
  const activitySurface = activityContext.projection.surface;
  const activitySurfaceKind = activitySurface.kind;
  const activitySurfaceId = activitySurface.surface_id;
  const collapseSurface = {
    kind: activitySurfaceKind,
    surface_id: activitySurfaceId,
  } satisfies ConversationCollapseSurface;
  const [collapseState, setCollapseState] = useState(() =>
    createConversationCollapseState(collapseSurface),
  );
  const collapseStateForSurface = reconcileConversationCollapseState(
    collapseState,
    collapseSurface,
  );
  const { collapsed, expanded } = collapseStateForSurface;
  const expandLabel = expanded ? "还原对话视窗" : "放大对话视窗";
  const surfaceVisible = active && aiConversation.state.open;

  useEffect(() => {
    setCollapseState((current) =>
      reconcileConversationCollapseState(current, {
        kind: activitySurfaceKind,
        surface_id: activitySurfaceId,
      }),
    );
  }, [activitySurfaceId, activitySurfaceKind]);

  useEffect(() => {
    const layer = layerRef.current;
    if (layer === null || typeof ResizeObserver === "undefined") return;
    const publishViewport = () => {
      const bounds = layer.getBoundingClientRect();
      aiConversation.dispatch({
        type: "ai.viewport_changed",
        viewport: { width: bounds.width, height: bounds.height },
      });
    };
    publishViewport();
    const observer = new ResizeObserver(publishViewport);
    observer.observe(layer);
    return () => observer.disconnect();
  }, [aiConversation.dispatch]);

  function beginInteraction(
    event: ReactPointerEvent<HTMLElement>,
    kind: PointerInteraction["kind"],
    direction: ResizeDirection | null,
  ) {
    if (expanded || event.button !== 0) return;
    event.preventDefault();
    event.currentTarget.setPointerCapture(event.pointerId);
    interaction.current = {
      kind,
      direction,
      pointerId: event.pointerId,
      startX: event.clientX,
      startY: event.clientY,
      startRect: aiConversation.state.rect,
    };
  }

  function continueInteraction(event: ReactPointerEvent<HTMLElement>) {
    const current = interaction.current;
    if (current === null || current.pointerId !== event.pointerId) return;
    const deltaX = event.clientX - current.startX;
    const deltaY = event.clientY - current.startY;
    if (current.kind === "move") {
      aiConversation.dispatch({
        type: "ai.move",
        x: current.startRect.x + deltaX,
        y: current.startRect.y + deltaY,
      });
      return;
    }
    if (current.direction === null) return;
    aiConversation.dispatch({
      type: "ai.resize",
      rect: resizeRect(
        current.startRect,
        current.direction,
        deltaX,
        deltaY,
        AI_FLOATING_MIN_WIDTH,
        AI_FLOATING_MIN_HEIGHT,
        aiConversation.state.viewport.width,
        aiConversation.state.viewport.height,
      ),
    });
  }

  function endInteraction(event: ReactPointerEvent<HTMLElement>) {
    const current = interaction.current;
    if (current === null || current.pointerId !== event.pointerId) return;
    interaction.current = null;
    if (event.currentTarget.hasPointerCapture(event.pointerId)) {
      event.currentTarget.releasePointerCapture(event.pointerId);
    }
  }

  return (
    <div
      className="conversation-floating-layer"
      ref={layerRef}
      data-open={surfaceVisible}
      data-collapsed={collapsed}
      data-visual-scope={visualStyle === undefined ? undefined : "instance"}
      style={visualStyle}
    >
      {surfaceVisible ? (
        <aside
          className="conversation-floating-panel"
          aria-label="对话视窗"
          data-activity-kind={activityContext.projection.surface.kind}
          data-activity-id={activitySurfaceId}
          data-expanded={expanded}
          hidden={collapsed}
          style={expanded ? { opacity: windowOpacity } : {
            left: aiConversation.state.rect.x,
            top: aiConversation.state.rect.y,
            width: aiConversation.state.rect.width,
            height: aiConversation.state.rect.height,
            opacity: windowOpacity,
          }}
          {...effectAttributes("corner_pop")}
        >
          <header className="conversation-floating-header">
            <button
              type="button"
              className="conversation-floating-drag-area"
              aria-label="移动对话视窗"
              disabled={expanded}
              onPointerDown={(event) => beginInteraction(event, "move", null)}
              onPointerMove={continueInteraction}
              onPointerUp={endInteraction}
              onPointerCancel={endInteraction}
              {...effectAttributes("press_feedback")}
            >
              <MessageSquareText size={16} aria-hidden="true" />
              <span>对话</span>
            </button>
            <button
              type="button"
              className="conversation-floating-expand"
              aria-label={expandLabel}
              title={expandLabel}
              aria-pressed={expanded}
              onClick={() => {
                interaction.current = null;
                setCollapseState({ ...collapseStateForSurface, expanded: !expanded });
              }}
              {...effectAttributes("press_feedback")}
            >
              {expanded ? <Minimize2 size={16} aria-hidden="true" /> : <Maximize2 size={16} aria-hidden="true" />}
            </button>
            <button
              type="button"
              className="conversation-floating-close"
              aria-label="收起对话视窗"
              title="收起"
              onClick={() =>
                setCollapseState(
                  createConversationCollapseState(collapseSurface, true),
                )
              }
              {...effectAttributes("press_feedback")}
            >
              <X size={16} aria-hidden="true" />
            </button>
          </header>
          <div className={expanded ? "conversation-floating-content conversation-page-host" : "conversation-floating-content"}>
            <ConversationPageContext value={expanded}>
              <ConversationWindowSurface
                active={!collapsed}
                nativeBrowserAvailable={workspacePage.kind === "local_personal" &&
                  aiConversation.nativeDirectoryReadyWorkspaceId === workspacePage.workspace_id}
                aiConversation={aiConversation}
                aiActivityContext={activityContext}
                modeStatus={modeStatus}
                serverRuntimes={serverRuntimes}
                workspacePage={workspacePage}
              />
            </ConversationPageContext>
          </div>
          {!expanded && resizeDirections.map((direction) => (
            <div
              key={direction}
              className={`window-resize-handle resize-${direction}`}
              onPointerDown={(event) =>
                beginInteraction(event, "resize", direction)
              }
              onPointerMove={continueInteraction}
              onPointerUp={endInteraction}
              onPointerCancel={endInteraction}
            />
          ))}
        </aside>
      ) : null}
      {surfaceVisible && collapsed ? (
        <button
          type="button"
          className="conversation-floating-restore"
          aria-label="重新打开对话视窗"
          title="打开对话"
          onClick={() =>
            setCollapseState(
              createConversationCollapseState(collapseSurface, false),
            )
          }
          {...effectAttributes("press_feedback")}
        >
          <MessageSquareText size={20} aria-hidden="true" />
        </button>
      ) : null}
    </div>
  );
}
