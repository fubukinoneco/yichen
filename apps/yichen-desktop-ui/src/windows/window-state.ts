import type {
  ComponentBackgroundPolicy,
  ComponentRenderTarget,
  ComponentViewBinding,
  DesktopLayoutSnapshot,
  DesktopLayoutWindow,
} from "../../../../.tmp/yichen-contracts/index.js";
import { AI_DESKTOP_WINDOW_ID } from "../ai/ai-surface-policy.js";
import {
  fixedModuleWindowDefinition,
  fixedModuleInstanceProjectionSupported,
  sameModuleInstanceBinding,
  type FixedModuleInstanceProjection,
  type ModuleInstancePresentation,
  type ModuleInstanceBinding,
} from "../modules/fixed-module-window-registry.js";
import { snapResizedWindowRect, snapWindowRect } from "./window-layout.js";
import { DEFAULT_DESKTOP_ID, DEFAULT_DESKTOP_NAME } from "./desktop-page-name.js";
export { DEFAULT_DESKTOP_ID } from "./desktop-page-name.js";

export type WindowId = string;

export type WindowPresentation = "desktop" | "minimized" | "closed";

export type WindowRect = Readonly<{
  x: number;
  y: number;
  width: number;
  height: number;
}>;

export type WindowViewport = Readonly<{
  width: number;
  height: number;
}>;

type DesktopWindowContent =
  | Readonly<{
      kind: "workspace_summary";
      contextRef: string;
    }>
  | Readonly<{
      kind: "component_view";
      contextRef: string;
      bindingId: string;
      bindingRevision: number;
      instanceId: string;
      componentId: string;
      viewId: string;
      desktopSessionId: string;
      renderTarget: ComponentRenderTarget;
      viewportStyleId: string;
      styleProfileRef: string;
      backgroundPolicy?: ComponentBackgroundPolicy;
      businessObjectRef: string | null;
      transientComponentProjection?: Readonly<{
        viewId: string;
        viewportStyleId: string;
        styleProfileRef: string;
      }>;
    }>
  | Readonly<{
      kind: "browser";
      contextRef: string;
      browserUrl: string | null;
      browserLabel?: string | null;
    }>
  | Readonly<{
      kind: "ai_conversation";
      contextRef: "system.ai-conversation";
    }>
  | Readonly<{
      kind: "server_forum";
      contextRef: string;
    }>
  | Readonly<{
      kind: "fixed_module";
      contextRef: string;
      moduleInstance?: FixedModuleInstanceProjection;
    }>;

type DesktopWindowInputFields = Readonly<{
  id: WindowId;
  title: string;
  rect: WindowRect;
  minWidth: number;
  minHeight: number;
  maxWidth?: number | null;
  maxHeight?: number | null;
  resizable?: boolean;
  locked?: boolean;
}>;

export type DesktopWindowInput = DesktopWindowInputFields &
  DesktopWindowContent;

export type ComponentDesktopWindowInput = DesktopWindowInputFields &
  Extract<DesktopWindowContent, { kind: "component_view" }>;

export type DesktopWindowRecord = Readonly<{
  desktopId: string;
  /**
   * Authoritative projection presentation. It remains optional only while old
   * in-memory/test records are migrated through `windowPresentation`.
   */
  presentation?: WindowPresentation;
  /** Legacy compatibility mirror: true for minimized or closed projections. */
  hidden: boolean;
  zIndex: number;
  maximized: boolean;
  restoreRect: WindowRect | null;
  maxWidth: number | null;
  maxHeight: number | null;
  resizable: boolean;
  locked: boolean;
}> &
  DesktopWindowInput;

export type WindowManagerState = Readonly<{
  desktops: ReadonlyArray<DesktopDefinition>;
  activeDesktopId: string;
  windows: ReadonlyArray<DesktopWindowRecord>;
  activeWindowId: WindowId | null;
  nextZIndex: number;
  viewport: WindowViewport;
  layoutMode: "locked" | "editing";
  layoutStrategy: "overlap" | "magnetic";
  layoutRevision: number;
  layoutEpoch: number;
  perDesktopHostWindow: boolean;
  hostWindowSize: WindowViewport;
  uiScale: number;
  hostRestorePending: boolean;
  editBaseline: WindowEditBaseline | null;
  pendingLayoutWindows: ReadonlyArray<PendingDesktopLayoutWindow>;
}>;

type PendingDesktopLayoutWindow = Readonly<{
  desktopId: string;
  window: DesktopLayoutWindow;
}>;

export type PendingComponentProjection = Readonly<{
  desktopId: string;
  windowId: string;
  instanceId: string;
  componentId: string;
  viewId: string;
  styleProfileRef: string;
  presentation: WindowPresentation;
  hidden: boolean;
}>;

export type InvalidPendingComponentProjection = Readonly<{
  desktopId: string;
  windowId: string;
  instanceId: string;
  componentId: string | null;
  reason:
    | "instance_id_missing"
    | "component_id_missing"
    | "view_id_missing"
    | "style_profile_missing";
}>;

type WindowEditBaseline = Readonly<{
  desktops: ReadonlyArray<DesktopDefinition>;
  activeDesktopId: string;
  windows: ReadonlyArray<DesktopWindowRecord>;
  activeWindowId: WindowId | null;
  nextZIndex: number;
  hostWindowSize: WindowViewport;
  uiScale: number;
  layoutStrategy: "overlap" | "magnetic";
}>;

export type DesktopDefinition = Readonly<{
  desktopId: string;
  name: string;
  layoutStrategy: "overlap" | "magnetic";
  hostWindowSize: WindowViewport;
  activeWindowId: WindowId | null;
  nextZIndex: number;
}>;

export const MAX_WORKSPACE_DESKTOPS = 5;
// Mirrors DESKTOP_LAYOUT_MAX_WINDOWS in yichen-contracts.
export const MAX_DESKTOP_LAYOUT_WINDOWS = 128;
const DESIGN_DESKTOP_WINDOW_TARGET = "system.design_window";
const DESIGN_DESKTOP_WINDOW_ID = `fixed-module:${DESIGN_DESKTOP_WINDOW_TARGET}`;
export const DEFAULT_DESKTOP_HOST_SIZE: WindowViewport = { width: 1_280, height: 800 };
export const MIN_DESKTOP_UI_SCALE = 0.75;
export const MAX_DESKTOP_UI_SCALE = 1.5;

export function conversationDesktopWindowInput(): Extract<
  DesktopWindowInput,
  { kind: "ai_conversation" }
> {
  return {
    id: AI_DESKTOP_WINDOW_ID,
    kind: "ai_conversation",
    contextRef: "system.ai-conversation",
    title: "对话",
    rect: { x: 144, y: 72, width: 720, height: 520 },
    minWidth: 420,
    minHeight: 320,
  };
}

// A local desktop projection of the private workbench, not a workspace module capability.
export function designDesktopWindowInput(): Extract<DesktopWindowInput, { kind: "fixed_module" }> {
  return {
    id: DESIGN_DESKTOP_WINDOW_ID,
    kind: "fixed_module",
    contextRef: DESIGN_DESKTOP_WINDOW_TARGET,
    title: "设计窗口",
    rect: { x: 24, y: 24, width: 1080, height: 680 },
    minWidth: 540,
    minHeight: 400,
  };
}

export function isDesignDesktopWindow(window: Pick<DesktopWindowInput, "kind" | "contextRef">): boolean {
  return window.kind === "fixed_module" && window.contextRef === DESIGN_DESKTOP_WINDOW_TARGET;
}

function newDesktopDefaultWindows(): ReadonlyArray<DesktopWindowInput> {
  return [conversationDesktopWindowInput()];
}

export type DesktopMutationAction =
  | Readonly<{ type: "desktop.created"; name?: string }>
  | Readonly<{ type: "desktop.renamed"; desktopId: string; name: string }>
  | Readonly<{ type: "desktop.deleted"; desktopId: string }>;

export type WindowAction =
  | Readonly<{
      type: "window.open";
      window: DesktopWindowInput;
    }>
  | Readonly<{
      type: "window.component_projection_materialized";
      desktopId: string;
      binding: ComponentViewBinding;
      businessObjectRef?: string | null;
    }>
  | Readonly<{ type: "window.focus"; windowId: WindowId }>
  | Readonly<{ type: "window.maximized_changed"; windowId: WindowId; maximized: boolean }>
  | Readonly<{ type: "window.module_style_changed"; windowId: WindowId; presentation: ModuleInstancePresentation }>
  | Readonly<{ type: "window.module_instance_named"; moduleId: string; instanceId: string; title: string }>
  | Readonly<{ type: "window.module_instance_bound"; moduleId: string; instanceId: string; binding: ModuleInstanceBinding }>
  | Readonly<{ type: "window.visibility_toggled"; windowId: WindowId }>
  | Readonly<{
      type: "window.presentation_changed";
      windowId: WindowId;
      presentation: WindowPresentation;
    }>
  | Readonly<{
      type: "window.browser_updated";
      windowId: WindowId;
      url: string | null;
      title: string;
    }>
  | Readonly<{
      type: "window.browser_renamed";
      contextRef: string;
      label: string;
    }>
  | Readonly<{
      type: "window.component_instance_renamed";
      contextRef: string;
      label: string;
    }>
  | Readonly<{ type: "window.move"; windowId: WindowId; x: number; y: number }>
  | Readonly<{
      type: "window.resize";
      windowId: WindowId;
      rect: WindowRect;
    }>
  | Readonly<{ type: "window.close"; windowId: WindowId }>
  | Readonly<{ type: "window.lock_toggled"; windowId: WindowId }>
  | Readonly<{
      type: "window.style_changed";
      windowId: WindowId;
      styleProfileRef: string;
    }>
  | Readonly<{
      type: "window.component_rebound";
      windowId: WindowId;
      binding: ComponentViewBinding;
      projection?: "persistent" | "temporary_start" | "temporary_restore";
    }>
  | Readonly<{
      type: "window.instance_suspended";
      kind: "component_view";
      contextRef: string;
    }>
  | Readonly<{
      type: "window.instance_removed";
      kind: "browser" | "component_view" | "server_forum";
      contextRef: string;
    }>
  | Readonly<{
      type: "window.module_instance_removed";
      moduleId: "system.multimedia";
      instanceId: string;
    }>
  | Readonly<{
      type: "window.instance_remove_committed";
      kind: "browser" | "component_view" | "server_forum";
      contextRef: string;
      revision: number;
    }>
  | Readonly<{
      type: "window.pending_component_projection_remove_committed";
      desktopId: string;
      windowId: string;
      revision: number;
    }>
  | Readonly<{
      type: "window.viewport_changed";
      viewport: WindowViewport;
      scope?: Readonly<{ desktopId: string; layoutEpoch: number }>;
    }>
  | Readonly<{
      type: "window.host_resized";
      size: WindowViewport;
      scope?: Readonly<{ desktopId: string; layoutEpoch: number }>;
    }>
  | DesktopMutationAction
  | Readonly<{ type: "desktop.switched"; desktopId: string }>
  | Readonly<{
      type: "desktop.commit_succeeded";
      mutation: DesktopMutationAction;
      revision: number;
    }>
  | Readonly<{ type: "layout.edit_started" }>
  | Readonly<{
      type: "layout.strategy_changed";
      strategy: "overlap" | "magnetic";
    }>
  | Readonly<{ type: "layout.ui_scale_changed"; scale: number }>
  | Readonly<{
      type: "window.snap_commit";
      windowId: WindowId;
      direction?: string | null;
    }>
  | Readonly<{ type: "layout.edit_cancelled" }>
  | Readonly<{ type: "layout.save_succeeded"; revision: number }>
  | Readonly<{
      type: "layout.projection_save_succeeded";
      revision: number;
    }>
  | Readonly<{
      type: "layout.host_restore_completed";
      revision: number;
      layoutEpoch: number;
      desktopId: string;
      viewport: WindowViewport;
    }>
  | Readonly<{
      type: "layout.host_restore_aborted";
      revision: number;
      layoutEpoch: number;
      desktopId: string;
    }>
  | Readonly<{
      type: "layout.loaded";
      snapshot: DesktopLayoutSnapshot;
      personalWorkspaceId: string | null;
      restoreHostWindow?: boolean;
    }>;

export const initialWindowManagerState: WindowManagerState = {
  desktops: [
    {
      desktopId: DEFAULT_DESKTOP_ID,
      name: DEFAULT_DESKTOP_NAME,
      layoutStrategy: "overlap",
      hostWindowSize: DEFAULT_DESKTOP_HOST_SIZE,
      activeWindowId: null,
      nextZIndex: 1,
    },
  ],
  activeDesktopId: DEFAULT_DESKTOP_ID,
  windows: [],
  activeWindowId: null,
  nextZIndex: 1,
  viewport: { width: 908, height: 612 },
  layoutMode: "locked",
  layoutStrategy: "overlap",
  layoutRevision: 0,
  layoutEpoch: 0,
  perDesktopHostWindow: true,
  hostWindowSize: DEFAULT_DESKTOP_HOST_SIZE,
  uiScale: 1,
  hostRestorePending: false,
  editBaseline: null,
  pendingLayoutWindows: [],
};

export function windowReducer(
  state: WindowManagerState,
  action: WindowAction,
): WindowManagerState {
  switch (action.type) {
    case "window.component_projection_materialized": {
      if (
        action.binding.state !== "active" ||
        action.binding.view_kind !== "window" ||
        action.binding.logical_desktop_id !== action.desktopId ||
        !state.desktops.some(
          (desktop) => desktop.desktopId === action.desktopId,
        )
      ) {
        return state;
      }
      const input: ComponentDesktopWindowInput = {
        ...componentWindowFromBinding(action.binding),
        businessObjectRef: action.businessObjectRef ?? null,
      };
      if (state.activeDesktopId === action.desktopId) {
        return windowReducer(state, { type: "window.open", window: input });
      }
      const activeDesktopId = state.activeDesktopId;
      const targeted = projectDesktopForWindowOpen(state, action.desktopId);
      const materialized = windowReducer(targeted, {
        type: "window.open",
        window: input,
      });
      return restoreActiveDesktopProjection(
        { ...materialized, viewport: state.viewport },
        activeDesktopId,
      );
    }
    case "window.open": {
      if (isDesignDesktopWindow(action.window)
        ? (!state.perDesktopHostWindow || action.window.id !== DESIGN_DESKTOP_WINDOW_ID)
        : action.window.id === DESIGN_DESKTOP_WINDOW_ID) return state;
      if (action.window.kind === "fixed_module" &&
        (fixedModuleWindowDefinition(action.window.contextRef)?.instanceProjection !== undefined || action.window.moduleInstance !== undefined) &&
        !fixedModuleInstanceProjectionSupported(action.window.contextRef, action.window.moduleInstance)) return state;
      const existing = state.windows.find(
        (window) =>
          window.desktopId === state.activeDesktopId &&
          (window.id === action.window.id ||
            sameWindowTarget(window, action.window)),
      );
      if (existing !== undefined) {
        if (existing.kind === "fixed_module" && action.window.kind === "fixed_module" &&
          existing.moduleInstance !== undefined && action.window.moduleInstance !== undefined) {
          const input = action.window;
          const inputInstance = action.window.moduleInstance;
          const updated = { ...state, windows: state.windows.map(window =>
            window.kind === "fixed_module" && window.contextRef === input.contextRef && window.moduleInstance !== undefined && window.moduleInstance.instanceId === inputInstance.instanceId ? {
              ...window,
              title: input.title,
              moduleInstance: { ...window.moduleInstance, binding: inputInstance.binding },
              ...(window.id !== existing.id || window.desktopId !== state.activeDesktopId ? {} : { presentation: "desktop" as const, hidden: false }),
            } : window) };
          return focusWindow(updated, existing.id);
        }
        if (
          existing.kind === "component_view" &&
          action.window.kind === "component_view"
        ) {
          const maxWidth = action.window.maxWidth ?? null;
          const maxHeight = action.window.maxHeight ?? null;
          const resizable = action.window.resizable ?? true;
          const updated: WindowManagerState = {
            ...state,
            windows: state.windows.map((window) =>
              window.desktopId === state.activeDesktopId &&
              window.id === existing.id
                ? {
                    ...window,
                    ...action.window,
                    id: existing.id,
                    presentation: "desktop",
                    hidden: false,
                    rect: window.rect,
                    maxWidth,
                    maxHeight,
                    resizable,
                    styleProfileRef: existing.styleProfileRef,
                    locked: window.locked,
                    maximized: window.maximized,
                    restoreRect: window.restoreRect,
                  }
                : window,
            ),
          };
          return focusWindow(updated, existing.id);
        }
        if (existing.kind === "browser" && action.window.kind === "browser") {
          const browserInput = action.window;
          const browserLabel =
            browserInput.browserLabel ?? existing.browserLabel ?? null;
          const maxWidth = action.window.maxWidth ?? null;
          const maxHeight = action.window.maxHeight ?? null;
          const resizable = action.window.resizable ?? true;
          const updated: WindowManagerState = {
            ...state,
            windows: state.windows.map((window) =>
              window.desktopId === state.activeDesktopId &&
              window.id === existing.id
                ? {
                    ...window,
                    ...action.window,
                    id: existing.id,
                    presentation: "desktop",
                    hidden: false,
                    rect: window.rect,
                    maxWidth,
                    maxHeight,
                    resizable,
                    locked: window.locked,
                    maximized: window.maximized,
                    restoreRect: window.restoreRect,
                    browserLabel,
                    title: browserLabel ?? browserInput.title,
                  }
                : window,
            ),
          };
          return focusWindow(updated, existing.id);
        }
        return focusWindow(
          updateWindow(state, existing.id, (window) => ({
            ...window,
            presentation: "desktop",
            hidden: false,
          })),
          existing.id,
        );
      }
      let retainedWindows = state.windows;
      if (action.window.kind === "component_view") {
        const { instanceId, desktopSessionId } = action.window;
        retainedWindows = state.windows.filter(
          (window) =>
            window.desktopId !== state.activeDesktopId ||
            window.kind !== "component_view" ||
            window.instanceId !== instanceId ||
            window.desktopSessionId !== desktopSessionId,
        );
      }
      const maxWidth = action.window.maxWidth ?? null;
      const maxHeight = action.window.maxHeight ?? null;
      const resizable = action.window.resizable ?? true;
      const componentWindow =
        action.window.kind === "component_view" ? action.window : null;
      const pendingComponentTargetId =
        componentWindow === null
          ? null
          : selectPendingComponentTargetId(
              state.pendingLayoutWindows,
              state.activeDesktopId,
              componentWindow,
            );
      const pendingLayout =
        componentWindow === null || pendingComponentTargetId === null
          ? undefined
          : state.pendingLayoutWindows.find((item) => {
              const pending = item.window;
              return (
                item.desktopId === state.activeDesktopId &&
                pending.kind === "component_view" &&
                pending.target_id === pendingComponentTargetId &&
                sameComponentLayoutTarget(pending, componentWindow)
              );
            });
      const restoreViewport = state.hostRestorePending
        ? desktopHostViewport(activeDesktopHostWindowSize(state), state.uiScale)
        : state.viewport;
      const restoredPresentation =
        pendingLayout === undefined
          ? "desktop"
          : layoutWindowPresentation(pendingLayout.window) === "closed"
            ? "desktop"
            : layoutWindowPresentation(pendingLayout.window);
      const record: DesktopWindowRecord = {
        ...action.window,
        desktopId: state.activeDesktopId,
        // Closed projections are not materialized at startup; reaching this
        // branch for one means the user explicitly reopened it. Minimized
        // projections are materialized so their runtime lease can remain active.
        presentation: restoredPresentation,
        hidden: restoredPresentation !== "desktop",
        rect: clampWindowRect(
          pendingLayout?.window.maximized
            ? viewportRect(restoreViewport)
            : (pendingLayout?.window.rect ?? action.window.rect),
          action.window.minWidth,
          action.window.minHeight,
          restoreViewport,
          maxWidth,
          maxHeight,
        ),
        maxWidth,
        maxHeight,
        resizable,
        ...(componentWindow === null
          ? {}
          : {
              styleProfileRef:
                pendingLayout?.window.style_profile_ref ??
                componentWindow.styleProfileRef,
            }),
        locked: pendingLayout?.window.locked ?? action.window.locked ?? false,
        zIndex: pendingLayout?.window.z_order ?? state.nextZIndex,
        maximized: pendingLayout?.window.maximized ?? false,
        restoreRect:
          pendingLayout?.window.maximized === true
            ? clampWindowRect(
                pendingLayout.window.rect,
                action.window.minWidth,
                action.window.minHeight,
                restoreViewport,
                maxWidth,
                maxHeight,
              )
            : null,
      };
      const consumedComponentLayouts =
        pendingLayout === undefined ? [] : [pendingLayout];
      return syncActiveDesktopMetadata({
        ...state,
        windows: [...retainedWindows, record],
        activeWindowId:
          windowPresentation(record) === "desktop"
            ? record.id
            : state.activeWindowId,
        nextZIndex: Math.max(state.nextZIndex + 1, record.zIndex + 1),
        pendingLayoutWindows:
          consumedComponentLayouts.length === 0
            ? state.pendingLayoutWindows
            : state.pendingLayoutWindows.filter(
                (item) => !consumedComponentLayouts.includes(item),
              ),
      });
    }
    case "window.module_instance_bound": {
      let changed = false;
      const windows = state.windows.map(window => {
        if (window.kind !== "fixed_module" || window.contextRef !== action.moduleId || window.moduleInstance === undefined || window.moduleInstance.instanceId !== action.instanceId ||
          !fixedModuleInstanceProjectionSupported(action.moduleId, { ...window.moduleInstance, binding: action.binding }) ||
          sameModuleInstanceBinding(window.moduleInstance.binding, action.binding)) return window;
        changed = true;
        return { ...window, moduleInstance: { ...window.moduleInstance, binding: action.binding } };
      });
      return changed ? { ...state, windows } : state;
    }
    case "window.module_instance_named": {
      const title = action.title.trim();
      if (title.length === 0 || title.length > 256) return state;
      return { ...state, windows: state.windows.map(window =>
        window.kind === "fixed_module" && window.contextRef === action.moduleId &&
        window.moduleInstance?.instanceId === action.instanceId ? { ...window, title } : window) };
    }
    case "window.module_style_changed": {
      return updateWindow(state, action.windowId, window => {
        if (window.kind !== "fixed_module" || window.moduleInstance === undefined) return window;
        const definition = fixedModuleWindowDefinition(window.contextRef);
        const style = definition?.instanceProjection?.styles.find(style => style.id === action.presentation);
        if (style === undefined || window.moduleInstance.presentation === style.id) return window;
        return {
          ...window,
          moduleInstance: { ...window.moduleInstance, presentation: style.id },
          minWidth: style.minWidth,
          minHeight: style.minHeight,
          rect: clampWindowRect(window.rect, style.minWidth, style.minHeight, state.viewport),
        };
      });
    }
    case "window.focus":
      return focusWindow(state, action.windowId);
    case "window.maximized_changed": {
      const updated = updateWindow(state, action.windowId, window => {
        if (windowPresentation(window) !== "desktop" || !window.resizable ||
          window.maximized === action.maximized) return window;
        return action.maximized
          ? { ...window, maximized: true, restoreRect: window.rect, rect: viewportRect(state.viewport) }
          : {
            ...window,
            maximized: false,
            restoreRect: null,
            rect: clampWindowRect(
              window.restoreRect ?? window.rect, window.minWidth, window.minHeight,
              state.viewport, window.maxWidth, window.maxHeight,
            ),
          };
      });
      return updated === state ? state : focusWindow(updated, action.windowId);
    }
    case "window.visibility_toggled": {
      const target = state.windows.find(
        (window) =>
          window.desktopId === state.activeDesktopId &&
          window.id === action.windowId,
      );
      if (target === undefined) return state;
      return changeWindowPresentation(
        state,
        target,
        windowPresentation(target) === "desktop" ? "minimized" : "desktop",
      );
    }
    case "window.presentation_changed": {
      const target = state.windows.find(
        (window) =>
          window.desktopId === state.activeDesktopId &&
          window.id === action.windowId,
      );
      if (target === undefined) return state;
      if (
        state.layoutMode !== "editing" &&
        isWindowPresentationBlockedByLock(target, action.presentation)
      ) {
        return state;
      }
      return changeWindowPresentation(state, target, action.presentation);
    }
    case "window.browser_updated":
      return {
        ...state,
        windows: state.windows.map((window) =>
          window.desktopId === state.activeDesktopId &&
          window.id === action.windowId &&
          window.kind === "browser"
            ? {
                ...window,
                browserUrl: action.url,
                title:
                  window.browserLabel ??
                  (action.title.trim().slice(0, 120) ||
                    browserWindowTitle(action.url)),
              }
            : window,
        ),
      };
    case "window.browser_renamed": {
      const label = normalizeBrowserLabel(action.label);
      if (label.length === 0) return state;
      return {
        ...state,
        windows: state.windows.map((window) =>
          window.kind === "browser" && window.contextRef === action.contextRef
            ? { ...window, browserLabel: label, title: label }
            : window,
        ),
      };
    }
    case "window.component_instance_renamed": {
      const label = normalizeComponentInstanceLabel(action.label);
      if (label.length === 0) return state;
      return {
        ...state,
        windows: state.windows.map((window) =>
          window.kind === "component_view" &&
          window.contextRef === action.contextRef
            ? { ...window, title: label }
            : window,
        ),
      };
    }
    case "window.move":
      if (!windowMayChangeGeometry(state, action.windowId)) return state;
      return updateWindow(state, action.windowId, (window) =>
        window.maximized
          ? window
          : withWindowRect(
              window,
              clampWindowRect(
                { ...window.rect, x: action.x, y: action.y },
                window.minWidth,
                window.minHeight,
                state.viewport,
                window.maxWidth,
                window.maxHeight,
              ),
            ),
      );
    case "window.resize":
      if (!windowMayChangeGeometry(state, action.windowId)) return state;
      return updateWindow(state, action.windowId, (window) =>
        window.maximized || !window.resizable
          ? window
          : withWindowRect(
              window,
              clampWindowRect(
                action.rect,
                window.minWidth,
                window.minHeight,
                state.viewport,
                window.maxWidth,
                window.maxHeight,
              ),
            ),
      );
    case "window.snap_commit":
      if (
        state.layoutMode !== "editing" ||
        state.layoutStrategy !== "magnetic"
      ) {
        return state;
      }
      return updateWindow(state, action.windowId, (window) =>
        withWindowRect(
          window,
          clampWindowRect(
            action.direction
              ? snapResizedWindowRect(
                  window.rect,
                  window.id,
                  action.direction,
                  activeDesktopWindows(state),
                )
              : snapWindowRect(
                  window.rect,
                  window.id,
                  activeDesktopWindows(state),
                  state.viewport,
                ),
            window.minWidth,
            window.minHeight,
            state.viewport,
            window.maxWidth,
            window.maxHeight,
          ),
        ),
      );
    case "window.close": {
      const target = state.windows.find(
        (window) =>
          window.desktopId === state.activeDesktopId &&
          window.id === action.windowId &&
          windowPresentation(window) !== "closed",
      );
      if (target === undefined) return state;
      if (state.layoutMode !== "editing" && target.locked) return state;
      return changeWindowPresentation(state, target, "closed");
    }
    case "window.lock_toggled":
      if (state.layoutMode === "editing") return state;
      return updateWindow(state, action.windowId, (window) => ({
        ...window,
        locked: !window.locked,
      }));
    case "window.style_changed":
      return updateWindow(state, action.windowId, (window) =>
        window.kind === "component_view"
          ? { ...window, styleProfileRef: action.styleProfileRef }
          : window,
      );
    case "window.component_rebound":
      return updateWindow(state, action.windowId, (window) => {
        if (
          window.kind !== "component_view" ||
          action.binding.instance_id !== window.instanceId ||
          action.binding.binding_id !== window.bindingId ||
          action.binding.state !== "active"
        ) {
          return window;
        }
        const projection = action.projection ?? "persistent";
        const transient = window.transientComponentProjection;
        if (
          (projection === "temporary_start" && transient !== undefined) ||
          (projection === "temporary_restore" &&
            (transient === undefined ||
              action.binding.view_id !== transient.viewId ||
              action.binding.viewport_style_id !== transient.viewportStyleId ||
              action.binding.style_profile_ref !==
                transient.styleProfileRef)) ||
          (projection === "persistent" && transient !== undefined)
        ) {
          return window;
        }
        const geometry = action.binding.geometry;
        const rebound = {
          ...window,
          bindingRevision: action.binding.revision,
          viewId: action.binding.view_id,
          desktopSessionId: action.binding.desktop_session_id,
          renderTarget: action.binding.render_target,
          viewportStyleId: action.binding.viewport_style_id,
          styleProfileRef: action.binding.style_profile_ref,
          backgroundPolicy: action.binding.background_policy,
          title: action.binding.title,
          minWidth: geometry.min_width,
          minHeight: geometry.min_height,
          maxWidth: geometry.max_width,
          maxHeight: geometry.max_height,
          resizable: geometry.resizable,
          rect: clampWindowRect(
            window.rect,
            geometry.min_width,
            geometry.min_height,
            state.viewport,
            geometry.max_width,
            geometry.max_height,
          ),
        };
        if (projection === "temporary_start") {
          return {
            ...rebound,
            minWidth: window.minWidth,
            minHeight: window.minHeight,
            maxWidth: window.maxWidth,
            maxHeight: window.maxHeight,
            resizable: window.resizable,
            rect: window.rect,
            transientComponentProjection: {
              viewId: window.viewId,
              viewportStyleId: window.viewportStyleId,
              styleProfileRef: window.styleProfileRef,
            },
          };
        }
        if (projection === "temporary_restore") {
          const { transientComponentProjection: _temporary, ...restored } =
            rebound;
          return restored;
        }
        return rebound;
      });
    case "window.instance_suspended": {
      let changed = false;
      const windows = state.windows.map((window) => {
        if (
          window.kind !== action.kind ||
          window.contextRef !== action.contextRef ||
          windowPresentation(window) === "closed"
        ) {
          return window;
        }
        changed = true;
        return { ...window, presentation: "closed" as const, hidden: true };
      });
      const pendingLayoutWindows = state.pendingLayoutWindows.map((item) => {
        if (
          item.window.kind !== action.kind ||
          item.window.target_id !== action.contextRef ||
          layoutWindowPresentation(item.window) === "closed"
        ) {
          return item;
        }
        changed = true;
        return {
          ...item,
          window: {
            ...item.window,
            presentation: "closed" as const,
            hidden: true,
          },
        };
      });
      const editBaseline = closeInstanceInEditBaseline(
        state.editBaseline,
        action.kind,
        action.contextRef,
      );
      changed ||= editBaseline !== state.editBaseline;
      if (!changed) return state;
      return restoreActiveDesktopProjection(
        { ...state, windows, pendingLayoutWindows, editBaseline },
        state.activeDesktopId,
      );
    }
    case "window.module_instance_removed": {
      const retain = (window: DesktopWindowRecord) => window.kind !== "fixed_module" ||
        window.contextRef !== action.moduleId || window.moduleInstance?.instanceId !== action.instanceId;
      const windows = state.windows.filter(retain);
      const pendingLayoutWindows = state.pendingLayoutWindows.filter(item => item.window.kind !== "fixed_module" ||
        item.window.target_id !== action.moduleId || item.window.module_instance?.instance_id !== action.instanceId);
      const baseline = state.editBaseline;
      const baselineWindows = baseline?.windows.filter(retain);
      const editBaseline = baseline && baselineWindows ? {
        ...baseline, windows: baselineWindows,
        desktops: baseline.desktops.map(desktop => ({ ...desktop,
          activeWindowId: baselineWindows.some(window => window.id === desktop.activeWindowId) ? desktop.activeWindowId :
            highestWindowId(baselineWindows.filter(window => window.desktopId === desktop.desktopId && windowPresentation(window) === "desktop")),
        })),
        activeWindowId: baselineWindows.some(window => window.id === baseline.activeWindowId) ? baseline.activeWindowId :
          highestWindowId(baselineWindows.filter(window => window.desktopId === baseline.activeDesktopId && windowPresentation(window) === "desktop")),
      } : null;
      return restoreActiveDesktopProjection({ ...state, windows, pendingLayoutWindows, editBaseline }, state.activeDesktopId);
    }
    case "window.instance_removed": {
      const windows = state.windows.filter(
        (window) =>
          window.kind !== action.kind ||
          window.contextRef !== action.contextRef,
      );
      const pendingLayoutWindows = state.pendingLayoutWindows.filter(
        (item) =>
          item.window.kind !== action.kind ||
          item.window.target_id !== action.contextRef,
      );
      const editBaseline = removeInstanceFromEditBaseline(
        state.editBaseline,
        action.kind,
        action.contextRef,
      );
      if (
        windows.length === state.windows.length &&
        pendingLayoutWindows.length === state.pendingLayoutWindows.length &&
        editBaseline === state.editBaseline
      ) {
        return state;
      }
      const next = {
        ...state,
        windows,
        pendingLayoutWindows,
        editBaseline,
      };
      return restoreActiveDesktopProjection(next, state.activeDesktopId);
    }
    case "window.instance_remove_committed": {
      const updated = windowReducer(state, {
        type: "window.instance_removed",
        kind: action.kind,
        contextRef: action.contextRef,
      });
      return {
        ...updated,
        layoutRevision: Math.max(updated.layoutRevision, action.revision),
      };
    }
    case "window.pending_component_projection_remove_committed":
      return {
        ...withoutPendingComponentProjection(
          state,
          action.desktopId,
          action.windowId,
        ),
        layoutRevision: Math.max(state.layoutRevision, action.revision),
      };
    case "window.viewport_changed": {
      if (state.hostRestorePending || (action.scope !== undefined &&
          (action.scope.desktopId !== state.activeDesktopId ||
            action.scope.layoutEpoch !== state.layoutEpoch))) return state;
      const viewport = normalizeWindowViewport(action.viewport);
      if (
        viewport.width === state.viewport.width &&
        viewport.height === state.viewport.height
      ) {
        return state;
      }
      return {
        ...state,
        viewport,
        windows: clampActiveDesktopWindows(state, viewport),
      };
    }
    case "window.host_resized": {
      if (state.layoutMode !== "editing" || (action.scope !== undefined &&
          (action.scope.desktopId !== state.activeDesktopId ||
            action.scope.layoutEpoch !== state.layoutEpoch))) return state;
      const hostWindowSize = normalizeHostWindowSize(action.size);
      if (
        hostWindowSize.width === state.hostWindowSize.width &&
        hostWindowSize.height === state.hostWindowSize.height
      )
        return state;
      return {
        ...state,
        hostWindowSize,
        desktops: state.perDesktopHostWindow
          ? state.desktops.map((desktop) => desktop.desktopId === state.activeDesktopId
              ? { ...desktop, hostWindowSize }
              : desktop)
          : state.desktops,
      };
    }
    case "desktop.created": {
      if (
        state.layoutMode === "editing" ||
        state.desktops.length >= MAX_WORKSPACE_DESKTOPS
      ) {
        return state;
      }
      const desktopId = nextDesktopId(state.desktops);
      const desktop: DesktopDefinition = {
        desktopId,
        name: normalizeDesktopName(
          action.name ?? `桌面 ${state.desktops.length + 1}`,
        ),
        layoutStrategy: "overlap",
        hostWindowSize: state.hostWindowSize,
        activeWindowId: null,
        nextZIndex: 1,
      };
      const created = activateDesktopSurface(
        { ...state, desktops: [...state.desktops, desktop] },
        desktopId,
      );
      return seedNewDesktopDefaults(created, desktopId);
    }
    case "desktop.switched":
      if (state.layoutMode === "editing") return state;
      return activateDesktopSurface(state, action.desktopId);
    case "desktop.renamed": {
      if (state.layoutMode === "editing") return state;
      const name = normalizeDesktopName(action.name);
      if (name.length === 0) return state;
      return {
        ...state,
        desktops: state.desktops.map((desktop) =>
          desktop.desktopId === action.desktopId
            ? { ...desktop, name }
            : desktop,
        ),
      };
    }
    case "desktop.deleted": {
      if (state.layoutMode === "editing" || state.desktops.length <= 1) {
        return state;
      }
      const index = state.desktops.findIndex(
        (desktop) => desktop.desktopId === action.desktopId,
      );
      if (index < 0) return state;
      const desktops = state.desktops.filter(
        (desktop) => desktop.desktopId !== action.desktopId,
      );
      const windows = state.windows.filter(
        (window) => window.desktopId !== action.desktopId,
      );
      const pendingLayoutWindows = state.pendingLayoutWindows.filter(
        (item) => item.desktopId !== action.desktopId,
      );
      if (state.activeDesktopId !== action.desktopId) {
        return { ...state, desktops, windows, pendingLayoutWindows };
      }
      const nextDesktop = desktops[Math.min(index, desktops.length - 1)];
      return activateDesktopSurface(
        { ...state, desktops, windows, pendingLayoutWindows },
        nextDesktop?.desktopId ?? DEFAULT_DESKTOP_ID,
      );
    }
    case "desktop.commit_succeeded": {
      if (action.revision <= state.layoutRevision) return state;
      const updated = windowReducer(state, action.mutation);
      if (updated === state) return state;
      return { ...updated, layoutRevision: action.revision };
    }
    case "layout.edit_started":
      if (state.layoutMode === "editing" || state.hostRestorePending) {
        return state;
      }
      return {
        ...state,
        layoutMode: "editing",
        editBaseline: {
          desktops: state.desktops,
          activeDesktopId: state.activeDesktopId,
          windows: state.windows,
          activeWindowId: state.activeWindowId,
          nextZIndex: state.nextZIndex,
          hostWindowSize: state.hostWindowSize,
          uiScale: state.uiScale,
          layoutStrategy: state.layoutStrategy,
        },
      };
    case "layout.strategy_changed":
      if (state.layoutMode !== "editing") return state;
      return {
        ...state,
        layoutStrategy: action.strategy,
        desktops: state.desktops.map((desktop) =>
          desktop.desktopId === state.activeDesktopId
            ? { ...desktop, layoutStrategy: action.strategy }
            : desktop,
        ),
      };
    case "layout.ui_scale_changed":
      if (state.layoutMode !== "editing") return state;
      return {
        ...state,
        uiScale: clampUiScale(action.scale),
      };
    case "layout.edit_cancelled":
      if (state.layoutMode !== "editing" || state.editBaseline === null) {
        return state;
      }
      return {
        ...state,
        ...state.editBaseline,
        hostRestorePending: state.uiScale !== state.editBaseline.uiScale ||
          !sameHostSize(state.hostWindowSize, state.editBaseline.hostWindowSize),
        layoutMode: "locked",
        editBaseline: null,
      };
    case "layout.save_succeeded":
      if (
        state.layoutMode !== "editing" ||
        action.revision <= state.layoutRevision
      ) {
        return state;
      }
      return {
        ...state,
        windows: state.windows.map((window) =>
          window.desktopId === state.activeDesktopId
            ? { ...window, locked: true }
            : window,
        ),
        layoutMode: "locked",
        layoutRevision: action.revision,
        editBaseline: null,
      };
    case "layout.projection_save_succeeded":
      if (
        state.layoutMode === "editing" ||
        action.revision <= state.layoutRevision
      ) {
        return state;
      }
      return { ...state, layoutRevision: action.revision };
    case "layout.host_restore_completed": {
      if (
        !state.hostRestorePending ||
        action.desktopId !== state.activeDesktopId ||
        action.layoutEpoch !== state.layoutEpoch ||
        action.revision !== state.layoutRevision
      ) {
        return state;
      }
      const restoredViewport = normalizeWindowViewport(action.viewport);
      return {
        ...state,
        viewport: restoredViewport,
        hostRestorePending: false,
        windows: clampActiveDesktopWindows(state, restoredViewport),
      };
    }
    case "layout.host_restore_aborted":
      if (
        !state.hostRestorePending ||
        action.desktopId !== state.activeDesktopId ||
        action.layoutEpoch !== state.layoutEpoch ||
        action.revision !== state.layoutRevision
      ) {
        return state;
      }
      return { ...state, hostRestorePending: false };
    case "layout.loaded": {
      if (
        state.layoutMode === "editing" ||
        action.snapshot.revision < state.layoutRevision
      ) {
        return state;
      }
      const windows: DesktopWindowRecord[] = [];
      const perDesktopHostWindow = action.snapshot.desktop_id === "desktop.personal";
      const fallbackHostSize = normalizeHostWindowSize(action.snapshot.host_window);
      const uiScale = clampUiScale(action.snapshot.ui_scale);
      const pendingLayoutWindows: PendingDesktopLayoutWindow[] = [];
      const desktops = action.snapshot.desktops.map<DesktopDefinition>(
        (desktop) => {
          const hostWindowSize = perDesktopHostWindow && desktop.host_window !== undefined
            ? normalizeHostWindowSize(desktop.host_window)
            : fallbackHostSize;
          const restoreViewport = desktopHostViewport(hostWindowSize, uiScale);
          for (const window of desktop.windows) {
            const designTarget = window.kind === "fixed_module" && window.target_id === DESIGN_DESKTOP_WINDOW_TARGET;
            if (designTarget || window.window_id === DESIGN_DESKTOP_WINDOW_ID) {
              if (perDesktopHostWindow && designTarget && window.window_id === DESIGN_DESKTOP_WINDOW_ID && window.module_instance == null) {
                windows.push(restoredWindowRecord(desktop.desktop_id, window, restoreViewport, designDesktopWindowInput()));
              }
              continue;
            }
            if (window.kind === "component_view") {
              pendingLayoutWindows.push({
                desktopId: desktop.desktop_id,
                window,
              });
              continue;
            }
            if (
              window.kind === "workspace_summary" &&
              window.target_id === action.personalWorkspaceId
            ) {
              windows.push(
                restoredWindowRecord(
                  desktop.desktop_id,
                  window,
                  restoreViewport,
                  {
                    id: window.window_id,
                    kind: "workspace_summary",
                    contextRef: window.target_id,
                    title: "本机个人工作区",
                    minWidth: 360,
                    minHeight: 240,
                  },
                ),
              );
            } else if (window.kind === "browser") {
              windows.push(
                restoredWindowRecord(
                  desktop.desktop_id,
                  window,
                  restoreViewport,
                  {
                    id: window.window_id,
                    kind: "browser",
                    contextRef: window.target_id,
                    browserUrl: window.browser_url,
                    browserLabel: window.browser_label,
                    title:
                      window.browser_label ??
                      browserWindowTitle(window.browser_url),
                    minWidth: 420,
                    minHeight: 260,
                  },
                ),
              );
            } else if (window.kind === "ai_conversation") {
              windows.push(
                restoredWindowRecord(
                  desktop.desktop_id,
                  window,
                  restoreViewport,
                  {
                    id: window.window_id,
                    kind: "ai_conversation",
                    contextRef: "system.ai-conversation",
                    title: "对话",
                    minWidth: 420,
                    minHeight: 320,
                  },
                ),
              );
            } else if (window.kind === "server_forum") {
              windows.push(
                restoredWindowRecord(
                  desktop.desktop_id,
                  window,
                  restoreViewport,
                  {
                    id: window.window_id,
                    kind: "server_forum",
                    contextRef: window.target_id,
                    title: "服务器论坛",
                    minWidth: 480,
                    minHeight: 360,
                  },
                ),
              );
            } else if (window.kind === "fixed_module") {
              const definition = fixedModuleWindowDefinition(window.target_id);
              const storedInstance = window.module_instance;
              const moduleInstance: FixedModuleInstanceProjection | undefined = storedInstance == null ? undefined : {
                instanceId: storedInstance.instance_id,
                binding: storedInstance.binding.kind === "document" ? { kind: "document", documentId: storedInstance.binding.document_id } :
                  storedInstance.binding.kind === "source" ? { kind: "source", sourceId: storedInstance.binding.source_id } : { kind: storedInstance.binding.kind },
                presentation: storedInstance.presentation,
              };
              if ((definition?.instanceProjection !== undefined || moduleInstance !== undefined) &&
                !fixedModuleInstanceProjectionSupported(window.target_id, moduleInstance)) continue;
              const style = definition?.instanceProjection?.styles.find(style => style.id === moduleInstance?.presentation);
              windows.push(
                restoredWindowRecord(
                  desktop.desktop_id,
                  window,
                  restoreViewport,
                  {
                    id: window.window_id,
                    kind: "fixed_module",
                    contextRef: window.target_id,
                    ...(moduleInstance === undefined ? {} : { moduleInstance }),
                    title: definition?.title ?? "模组不可用",
                    minWidth: style?.minWidth ?? definition?.minWidth ?? 360,
                    minHeight: style?.minHeight ?? definition?.minHeight ?? 240,
                  },
                ),
              );
            }
          }
          const highestZ = desktop.windows.reduce(
            (highest, window) => Math.max(highest, window.z_order),
            0,
          );
          return {
            desktopId: desktop.desktop_id,
            name: desktop.name,
            layoutStrategy: desktop.layout_strategy ?? "overlap",
            hostWindowSize,
            activeWindowId: desktop.active_window_id,
            nextZIndex: Math.max(1, highestZ + 1),
          };
        },
      );
      const hostWindowSize = desktops.find((desktop) => desktop.desktopId === action.snapshot.active_desktop_id)?.hostWindowSize ?? fallbackHostSize;
      const hostRestorePending = action.restoreHostWindow === true || action.snapshot.saved_at_unix_ms !== null;
      const loaded: WindowManagerState = {
        ...state,
        desktops,
        activeDesktopId: action.snapshot.active_desktop_id,
        windows,
        activeWindowId: null,
        nextZIndex: 1,
        layoutRevision: action.snapshot.revision,
        layoutEpoch: state.layoutEpoch + 1,
        perDesktopHostWindow,
        hostWindowSize,
        uiScale,
        hostRestorePending,
        viewport: hostRestorePending && perDesktopHostWindow
          ? desktopHostViewport(hostWindowSize, uiScale)
          : state.viewport,
        editBaseline: null,
        pendingLayoutWindows,
      };
      const initialized = isPristineLayout(action.snapshot)
        ? action.snapshot.desktops.reduce(
            (manager, desktop) =>
              seedNewDesktopDefaults(manager, desktop.desktop_id),
            loaded,
          )
        : loaded;
      return restoreActiveDesktopProjection(
        initialized,
        action.snapshot.active_desktop_id,
      );
    }
  }
}

export function windowPresentation(
  window: Pick<DesktopWindowRecord, "hidden" | "presentation">,
): WindowPresentation {
  return window.presentation ?? (window.hidden ? "closed" : "desktop");
}

export function isWindowPresentationBlockedByLock(
  window: Pick<DesktopWindowRecord, "locked">,
  presentation: WindowPresentation,
): boolean {
  return window.locked && presentation === "closed";
}

export function layoutWindowPresentation(
  window: Pick<DesktopLayoutWindow, "hidden" | "presentation">,
): WindowPresentation {
  return window.presentation ?? (window.hidden ? "closed" : "desktop");
}

function changeWindowPresentation(
  state: WindowManagerState,
  target: DesktopWindowRecord,
  presentation: WindowPresentation,
): WindowManagerState {
  const hidden = presentation !== "desktop";
  if (target.presentation === presentation && target.hidden === hidden) {
    return presentation === "desktop" ? focusWindow(state, target.id) : state;
  }
  const windows = state.windows.map((window) =>
    window === target ? { ...window, presentation, hidden } : window,
  );
  const projected = { ...state, windows };
  if (presentation === "desktop") {
    return focusWindow(projected, target.id);
  }
  const active = windows
    .filter(
      (window) =>
        window.desktopId === state.activeDesktopId &&
        windowPresentation(window) === "desktop",
    )
    .reduce<DesktopWindowRecord | null>(
      (current, window) =>
        current === null || window.zIndex > current.zIndex ? window : current,
      null,
    );
  return syncActiveDesktopMetadata({
    ...projected,
    activeWindowId: active?.id ?? null,
  });
}

function focusWindow(
  state: WindowManagerState,
  windowId: WindowId,
): WindowManagerState {
  const target = state.windows.find(
    (window) =>
      window.desktopId === state.activeDesktopId &&
      window.id === windowId &&
      windowPresentation(window) === "desktop",
  );
  if (target === undefined || state.activeWindowId === windowId) return state;
  const nextZIndex = state.nextZIndex > 10_000 ? compactZIndexes(state) : state;
  return syncActiveDesktopMetadata({
    ...nextZIndex,
    windows: nextZIndex.windows.map((window) =>
      window.desktopId === state.activeDesktopId && window.id === windowId
        ? { ...window, zIndex: nextZIndex.nextZIndex }
        : window,
    ),
    activeWindowId: windowId,
    nextZIndex: nextZIndex.nextZIndex + 1,
  });
}

function updateWindow(
  state: WindowManagerState,
  windowId: WindowId,
  update: (window: DesktopWindowRecord) => DesktopWindowRecord,
): WindowManagerState {
  let changed = false;
  const windows = state.windows.map((window) => {
    if (window.desktopId !== state.activeDesktopId || window.id !== windowId) {
      return window;
    }
    const updated = update(window);
    if (updated !== window) changed = true;
    return updated;
  });
  return changed ? { ...state, windows } : state;
}

function withWindowRect(
  window: DesktopWindowRecord,
  rect: WindowRect,
): DesktopWindowRecord {
  return window.rect.x === rect.x &&
    window.rect.y === rect.y &&
    window.rect.width === rect.width &&
    window.rect.height === rect.height
    ? window
    : { ...window, rect };
}

function windowMayChangeGeometry(
  state: WindowManagerState,
  windowId: WindowId,
): boolean {
  if (state.layoutMode === "editing") return true;
  return state.windows.some(
    (window) =>
      window.desktopId === state.activeDesktopId &&
      window.id === windowId &&
      windowPresentation(window) === "desktop" &&
      !window.locked,
  );
}

function sameWindowTarget(
  left: DesktopWindowRecord,
  right: DesktopWindowInput,
): boolean {
  if (left.kind !== right.kind) return false;
  if (left.kind === "component_view" && right.kind === "component_view") {
    return left.instanceId === right.instanceId;
  }
  if (left.kind === "fixed_module" && right.kind === "fixed_module" &&
    left.contextRef === "system.local_file_manager" && right.contextRef === left.contextRef) {
    return left.id === right.id;
  }
  if (left.kind === "fixed_module" && right.kind === "fixed_module" &&
    (left.contextRef === "system.notebook" || left.contextRef === "system.multimedia") && right.contextRef === left.contextRef) {
    return left.moduleInstance !== undefined && right.moduleInstance !== undefined &&
      left.moduleInstance.instanceId === right.moduleInstance.instanceId;
  }
  return left.contextRef === right.contextRef;
}

function selectPendingComponentTargetId(
  pendingWindows: ReadonlyArray<PendingDesktopLayoutWindow>,
  activeDesktopId: string,
  componentWindow: ComponentDesktopWindowInput,
): string | null {
  const exact = pendingWindows.find(
    (item) =>
      item.desktopId === activeDesktopId &&
      item.window.kind === "component_view" &&
      item.window.target_id === componentWindow.instanceId &&
      sameComponentLayoutTarget(item.window, componentWindow),
  );
  return exact?.window.target_id ?? null;
}

function sameComponentLayoutTarget(
  layout: DesktopLayoutWindow,
  componentWindow: ComponentDesktopWindowInput,
): boolean {
  return (
    layout.component_id === componentWindow.componentId &&
    layout.view_id === componentWindow.viewId &&
    layout.style_profile_ref === componentWindow.styleProfileRef
  );
}

export function pendingComponentProjections(
  state: WindowManagerState,
  desktopId = state.activeDesktopId,
  includeClosed = false,
): ReadonlyArray<PendingComponentProjection> {
  return state.pendingLayoutWindows.flatMap((item) => {
    const window = item.window;
    if (
      item.desktopId !== desktopId ||
      window.kind !== "component_view" ||
      (!includeClosed && layoutWindowPresentation(window) === "closed") ||
      window.component_id === null ||
      window.view_id === null ||
      window.style_profile_ref === null
    ) {
      return [];
    }
    return [
      {
        desktopId: item.desktopId,
        windowId: window.window_id,
        instanceId: window.target_id,
        componentId: window.component_id,
        viewId: window.view_id,
        styleProfileRef: window.style_profile_ref,
        presentation: layoutWindowPresentation(window),
        hidden: layoutWindowPresentation(window) !== "desktop",
      },
    ];
  });
}

/** Invalid component projections are metadata errors, not mount candidates. */
export function invalidPendingComponentProjections(
  state: WindowManagerState,
): ReadonlyArray<InvalidPendingComponentProjection> {
  return state.pendingLayoutWindows.flatMap((item) => {
    const window = item.window;
    if (window.kind !== "component_view") return [];
    const reason =
      window.target_id.length === 0
        ? ("instance_id_missing" as const)
        : window.component_id === null
          ? ("component_id_missing" as const)
          : window.view_id === null
            ? ("view_id_missing" as const)
            : window.style_profile_ref === null
              ? ("style_profile_missing" as const)
              : null;
    return reason === null
      ? []
      : [
          {
            desktopId: item.desktopId,
            windowId: window.window_id,
            instanceId: window.target_id,
            componentId: window.component_id,
            reason,
          },
        ];
  });
}

export function withoutPendingComponentProjection(
  state: WindowManagerState,
  desktopId: string,
  windowId: string,
): WindowManagerState {
  const pendingLayoutWindows = state.pendingLayoutWindows.filter(
    (item) =>
      item.desktopId !== desktopId ||
      item.window.window_id !== windowId ||
      item.window.kind !== "component_view",
  );
  return pendingLayoutWindows.length === state.pendingLayoutWindows.length
    ? state
    : { ...state, pendingLayoutWindows };
}

export function clampWindowRect(
  rect: WindowRect,
  minWidth: number,
  minHeight: number,
  viewport: WindowViewport,
  maxWidth: number | null = null,
  maxHeight: number | null = null,
): WindowRect {
  const normalized = normalizeWindowViewport(viewport);
  const widthLimit = Math.min(
    normalized.width,
    maxWidth === null ? normalized.width : Math.max(minWidth, maxWidth),
  );
  const heightLimit = Math.min(
    normalized.height,
    maxHeight === null ? normalized.height : Math.max(minHeight, maxHeight),
  );
  const width = clamp(
    finite(rect.width),
    Math.min(minWidth, normalized.width),
    widthLimit,
  );
  const height = clamp(
    finite(rect.height),
    Math.min(minHeight, normalized.height),
    heightLimit,
  );
  return {
    x: clamp(finite(rect.x), 0, normalized.width - width),
    y: clamp(finite(rect.y), 0, normalized.height - height),
    width,
    height,
  };
}

export function componentWindowFromBinding(
  binding: ComponentViewBinding,
  x = 96,
  y = 72,
): ComponentDesktopWindowInput {
  if (binding.state !== "active" || binding.view_kind === "full_page") {
    throw new Error("component binding is not an active window view");
  }
  return {
    id: binding.binding_id,
    kind: "component_view",
    contextRef: binding.instance_id,
    bindingId: binding.binding_id,
    bindingRevision: binding.revision,
    instanceId: binding.instance_id,
    componentId: binding.component_id,
    viewId: binding.view_id,
    desktopSessionId: binding.desktop_session_id,
    renderTarget: binding.render_target,
    viewportStyleId: binding.viewport_style_id,
    styleProfileRef: binding.style_profile_ref,
    backgroundPolicy: binding.background_policy,
    businessObjectRef: null,
    title: binding.title,
    rect: {
      x,
      y,
      width: binding.geometry.default_width,
      height: binding.geometry.default_height,
    },
    minWidth: binding.geometry.min_width,
    minHeight: binding.geometry.min_height,
    maxWidth: binding.geometry.max_width,
    maxHeight: binding.geometry.max_height,
    resizable: binding.geometry.resizable,
  };
}

export function createLayoutSnapshot(
  state: WindowManagerState,
  desktopId = "desktop.personal",
): DesktopLayoutSnapshot {
  return {
    contract_version: 2,
    desktop_id: desktopId,
    revision: state.layoutRevision,
    saved_at_unix_ms: null,
    active_desktop_id: state.activeDesktopId,
    desktops: state.desktops.map((desktop) => {
      const records = state.windows
        .filter((window) => window.desktopId === desktop.desktopId &&
          (desktopId === "desktop.personal" || !isDesignDesktopWindow(window)))
        .sort((left, right) => left.zIndex - right.zIndex);
      const materializedComponentTargets = new Set(
        records
          .filter((window) => window.kind === "component_view")
          .map((window) =>
            window.kind === "component_view" ? window.instanceId : "",
          ),
      );
      const persistedWindows = [
        ...records.map((window) => ({
          zOrder: window.zIndex,
          window: layoutWindowFromRecord(
            window,
            window.zIndex,
            state.layoutMode === "editing" &&
              desktop.desktopId === state.activeDesktopId,
          ),
        })),
        ...state.pendingLayoutWindows
          .filter(
            (item) =>
              item.desktopId === desktop.desktopId &&
              item.window.kind === "component_view" &&
              !materializedComponentTargets.has(item.window.target_id),
          )
          .map((item) => ({
            zOrder: item.window.z_order,
            window: normalizedLayoutWindowPresentation(item.window),
          })),
      ]
        .sort((left, right) => left.zOrder - right.zOrder)
        .map<DesktopLayoutWindow>((entry, index) => ({
          ...entry.window,
          z_order: index + 1,
        }));
      const visibleIds = new Set(
        persistedWindows
          .filter((window) => layoutWindowPresentation(window) === "desktop")
          .map((window) => window.window_id),
      );
      return {
        desktop_id: desktop.desktopId,
        name: desktop.name,
        layout_strategy: desktop.layoutStrategy,
        ...(state.perDesktopHostWindow && desktopId === "desktop.personal"
          ? { host_window: desktop.hostWindowSize }
          : {}),
        windows: persistedWindows,
        active_window_id: visibleIds.has(desktop.activeWindowId ?? "")
          ? desktop.activeWindowId
          : null,
      };
    }),
    host_window: state.hostWindowSize,
    ui_scale: state.uiScale,
  };
}

export function hasLocalFilesWindowLayoutCapacity(
  state: WindowManagerState,
  localPersonal: boolean,
): boolean {
  if (!localPersonal) return true;
  const desktop = createLayoutSnapshot(state).desktops.find(
    (desktop) => desktop.desktop_id === state.activeDesktopId,
  );
  return (
    desktop !== undefined && desktop.windows.length < MAX_DESKTOP_LAYOUT_WINDOWS
  );
}

function layoutWindowFromRecord(
  window: DesktopWindowRecord,
  zOrder: number,
  forceLocked = false,
): DesktopLayoutWindow {
  const componentProjection =
    window.kind === "component_view"
      ? window.transientComponentProjection
      : undefined;
  const presentation = windowPresentation(window);
  return {
    window_id: window.id,
    kind: window.kind,
    target_id:
      window.kind === "component_view" ? window.instanceId : window.contextRef,
    component_id: window.kind === "component_view" ? window.componentId : null,
    view_id:
      window.kind === "component_view"
        ? (componentProjection?.viewId ?? window.viewId)
        : null,
    style_profile_ref:
      window.kind === "component_view"
        ? (componentProjection?.styleProfileRef ?? window.styleProfileRef)
        : null,
    browser_url: window.kind === "browser" ? window.browserUrl : null,
    browser_label:
      window.kind === "browser" ? (window.browserLabel ?? null) : null,
    ...(window.kind !== "fixed_module" || window.moduleInstance === undefined ? {} : {
      module_instance: {
        instance_id: window.moduleInstance.instanceId,
        binding: window.moduleInstance.binding.kind === "document" ? { kind: "document" as const, document_id: window.moduleInstance.binding.documentId } :
          window.moduleInstance.binding.kind === "source" ? { kind: "source" as const, source_id: window.moduleInstance.binding.sourceId } : { kind: window.moduleInstance.binding.kind },
        presentation: window.moduleInstance.presentation,
      },
    }),
    rect:
      window.maximized && window.restoreRect !== null
        ? window.restoreRect
        : window.rect,
    z_order: zOrder,
    maximized: window.maximized,
    presentation,
    hidden: presentation !== "desktop",
    locked: forceLocked || window.locked,
  };
}

function normalizedLayoutWindowPresentation(
  window: DesktopLayoutWindow,
): DesktopLayoutWindow {
  const presentation = layoutWindowPresentation(window);
  return {
    ...window,
    presentation,
    hidden: presentation !== "desktop",
  };
}

function restoredWindowRecord(
  desktopId: string,
  layout: DesktopLayoutWindow,
  viewport: WindowViewport,
  input: Readonly<
    {
      id: string;
      title: string;
      minWidth: number;
      minHeight: number;
    } & DesktopWindowContent
  >,
): DesktopWindowRecord {
  const restoreRect = clampWindowRect(
    layout.rect,
    input.minWidth,
    input.minHeight,
    viewport,
  );
  return {
    ...input,
    desktopId,
    presentation: layoutWindowPresentation(layout),
    hidden: layoutWindowPresentation(layout) !== "desktop",
    rect: layout.maximized ? viewportRect(viewport) : restoreRect,
    maxWidth: null,
    maxHeight: null,
    resizable: true,
    locked: layout.locked,
    zIndex: layout.z_order,
    maximized: layout.maximized,
    restoreRect: layout.maximized ? restoreRect : null,
  };
}

export function normalizeWindowViewport(
  viewport: WindowViewport,
): WindowViewport {
  return {
    width: Math.max(1, finite(viewport.width)),
    height: Math.max(1, finite(viewport.height)),
  };
}

function viewportRect(viewport: WindowViewport): WindowRect {
  const normalized = normalizeWindowViewport(viewport);
  return { x: 0, y: 0, width: normalized.width, height: normalized.height };
}

function compactZIndexes(state: WindowManagerState): WindowManagerState {
  const sorted = state.windows
    .filter((window) => window.desktopId === state.activeDesktopId)
    .sort((left, right) => left.zIndex - right.zIndex);
  const zIndexById = new Map(
    sorted.map((window, index) => [window.id, index + 1]),
  );
  return {
    ...state,
    windows: state.windows.map((window) => ({
      ...window,
      zIndex:
        window.desktopId === state.activeDesktopId
          ? (zIndexById.get(window.id) ?? window.zIndex)
          : window.zIndex,
    })),
    nextZIndex: sorted.length + 1,
  };
}

export function activeDesktopWindows(
  state: WindowManagerState,
  includeNonDesktop = false,
): ReadonlyArray<DesktopWindowRecord> {
  return state.windows.filter(
    (window) =>
      window.desktopId === state.activeDesktopId &&
      (includeNonDesktop || windowPresentation(window) === "desktop"),
  );
}

function closeInstanceInEditBaseline(
  baseline: WindowEditBaseline | null,
  kind: "component_view",
  contextRef: string,
): WindowEditBaseline | null {
  if (baseline === null) return null;
  let changed = false;
  const windows = baseline.windows.map((window) => {
    if (
      window.kind !== kind ||
      window.contextRef !== contextRef ||
      windowPresentation(window) === "closed"
    ) {
      return window;
    }
    changed = true;
    return { ...window, presentation: "closed" as const, hidden: true };
  });
  if (!changed) return baseline;
  const desktops = baseline.desktops.map((desktop) => {
    const desktopWindows = windows.filter(
      (window) =>
        window.desktopId === desktop.desktopId &&
        windowPresentation(window) === "desktop",
    );
    return {
      ...desktop,
      activeWindowId: desktopWindows.some(
        (window) => window.id === desktop.activeWindowId,
      )
        ? desktop.activeWindowId
        : highestWindowId(desktopWindows),
    };
  });
  const activeWindowId = windows.some(
    (window) =>
      window.desktopId === baseline.activeDesktopId &&
      windowPresentation(window) === "desktop" &&
      window.id === baseline.activeWindowId,
  )
    ? baseline.activeWindowId
    : highestWindowId(
        windows.filter(
          (window) =>
            window.desktopId === baseline.activeDesktopId &&
            windowPresentation(window) === "desktop",
        ),
      );
  return { ...baseline, desktops, windows, activeWindowId };
}

function removeInstanceFromEditBaseline(
  baseline: WindowEditBaseline | null,
  kind: "browser" | "component_view" | "server_forum",
  contextRef: string,
): WindowEditBaseline | null {
  if (baseline === null) return null;
  const windows = baseline.windows.filter(
    (window) => window.kind !== kind || window.contextRef !== contextRef,
  );
  if (windows.length === baseline.windows.length) return baseline;
  const desktops = baseline.desktops.map((desktop) => {
    const desktopWindows = windows.filter(
      (window) =>
        window.desktopId === desktop.desktopId &&
        windowPresentation(window) === "desktop",
    );
    const activeWindowId = desktopWindows.some(
      (window) => window.id === desktop.activeWindowId,
    )
      ? desktop.activeWindowId
      : highestWindowId(desktopWindows);
    return { ...desktop, activeWindowId };
  });
  const activeWindowId = windows.some(
    (window) =>
      window.desktopId === baseline.activeDesktopId &&
      windowPresentation(window) === "desktop" &&
      window.id === baseline.activeWindowId,
  )
    ? baseline.activeWindowId
    : highestWindowId(
        windows.filter(
          (window) =>
            window.desktopId === baseline.activeDesktopId &&
            windowPresentation(window) === "desktop",
        ),
      );
  return { ...baseline, desktops, windows, activeWindowId };
}

function highestWindowId(
  windows: ReadonlyArray<DesktopWindowRecord>,
): WindowId | null {
  return (
    windows.reduce<DesktopWindowRecord | null>(
      (current, window) =>
        current === null || window.zIndex > current.zIndex ? window : current,
      null,
    )?.id ?? null
  );
}

function syncActiveDesktopMetadata(
  state: WindowManagerState,
): WindowManagerState {
  return {
    ...state,
    desktops: state.desktops.map((desktop) =>
      desktop.desktopId === state.activeDesktopId
        ? {
            ...desktop,
            activeWindowId: state.activeWindowId,
            nextZIndex: state.nextZIndex,
          }
        : desktop,
    ),
  };
}

function restoreActiveDesktopProjection(
  state: WindowManagerState,
  desktopId: string,
): WindowManagerState {
  const desktop = state.desktops.find((item) => item.desktopId === desktopId);
  if (desktop === undefined) return state;
  const visible = state.windows.filter(
    (window) =>
      window.desktopId === desktopId &&
      windowPresentation(window) === "desktop",
  );
  const activeWindowId = visible.some(
    (window) => window.id === desktop.activeWindowId,
  )
    ? desktop.activeWindowId
    : (visible.reduce<DesktopWindowRecord | null>(
        (current, window) =>
          current === null || window.zIndex > current.zIndex ? window : current,
        null,
      )?.id ?? null);
  return {
    ...state,
    activeDesktopId: desktopId,
    layoutStrategy: desktop.layoutStrategy,
    activeWindowId,
    nextZIndex: Math.max(
      desktop.nextZIndex,
      ...state.windows
        .filter((window) => window.desktopId === desktopId)
        .map((window) => window.zIndex + 1),
      1,
    ),
  };
}

function activeDesktopHostWindowSize(state: WindowManagerState): WindowViewport {
  return state.perDesktopHostWindow
    ? state.desktops.find((desktop) => desktop.desktopId === state.activeDesktopId)?.hostWindowSize ?? state.hostWindowSize
    : state.hostWindowSize;
}

function desktopHostViewport(size: WindowViewport, uiScale: number): WindowViewport {
  return { width: Math.ceil(size.width / uiScale), height: Math.ceil(size.height / uiScale) };
}

function projectDesktopForWindowOpen(state: WindowManagerState, desktopId: string): WindowManagerState {
  const targeted = restoreActiveDesktopProjection(state, desktopId);
  return desktopId === state.activeDesktopId ? targeted : {
    ...targeted,
    viewport: desktopHostViewport(activeDesktopHostWindowSize(targeted), state.uiScale),
  };
}

function activateDesktopSurface(state: WindowManagerState, desktopId: string): WindowManagerState {
  if (desktopId === state.activeDesktopId) return state;
  const next = restoreActiveDesktopProjection(state, desktopId);
  if (next === state || !state.perDesktopHostWindow) return next;
  const hostWindowSize = activeDesktopHostWindowSize(next);
  return {
    ...next,
    hostWindowSize,
    hostRestorePending: true,
    viewport: desktopHostViewport(hostWindowSize, state.uiScale),
  };
}

function clampActiveDesktopWindows(state: WindowManagerState, viewport: WindowViewport): WindowManagerState["windows"] {
  return state.windows.map((window) => {
    if (window.desktopId !== state.activeDesktopId) return window;
    const clampRect = (rect: WindowRect) => clampWindowRect(
      rect, window.minWidth, window.minHeight, viewport, window.maxWidth, window.maxHeight,
    );
    return {
      ...window,
      rect: window.maximized ? viewportRect(viewport) : clampRect(window.rect),
      restoreRect: window.restoreRect === null ? null : clampRect(window.restoreRect),
    };
  });
}

function seedNewDesktopDefaults(
  state: WindowManagerState,
  desktopId: string,
): WindowManagerState {
  const previousDesktopId = state.activeDesktopId;
  let seeded = projectDesktopForWindowOpen(state, desktopId);
  for (const window of newDesktopDefaultWindows()) {
    seeded = windowReducer(seeded, { type: "window.open", window });
  }
  return desktopId === previousDesktopId
    ? seeded
    : restoreActiveDesktopProjection({ ...seeded, viewport: state.viewport }, previousDesktopId);
}

function isPristineLayout(snapshot: DesktopLayoutSnapshot): boolean {
  return (
    snapshot.revision === 0 &&
    snapshot.saved_at_unix_ms === null &&
    snapshot.desktops.every((desktop) => desktop.windows.length === 0)
  );
}

function nextDesktopId(desktops: ReadonlyArray<DesktopDefinition>): string {
  const used = new Set(desktops.map((desktop) => desktop.desktopId));
  for (let index = 1; index <= MAX_WORKSPACE_DESKTOPS + 1; index += 1) {
    const desktopId = `desktop.${index}`;
    if (!used.has(desktopId)) return desktopId;
  }
  return `desktop.${desktops.length + 1}`;
}

function normalizeDesktopName(value: string): string {
  return value.trim().replace(/\s+/g, " ").slice(0, 64);
}

function normalizeBrowserLabel(value: string): string {
  return [...value.trim()]
    .filter((character) => !/\p{Cc}/u.test(character))
    .slice(0, 96)
    .join("");
}

function normalizeComponentInstanceLabel(value: string): string {
  return [...value.trim()].slice(0, 96).join("");
}

export function normalizeHostWindowSize(size: WindowViewport): WindowViewport {
  return {
    width: clamp(finite(size.width), 960, 16_384),
    height: clamp(finite(size.height), 640, 16_384),
  };
}

function sameHostSize(left: WindowViewport, right: WindowViewport): boolean {
  return left.width === right.width && left.height === right.height;
}

function clampUiScale(value: number): number {
  if (!Number.isFinite(value)) return 1;
  return (
    Math.round(
      Math.min(MAX_DESKTOP_UI_SCALE, Math.max(MIN_DESKTOP_UI_SCALE, value)) *
        100,
    ) / 100
  );
}

function finite(value: number): number {
  return Number.isFinite(value) ? Math.round(value) : 0;
}

function clamp(value: number, minimum: number, maximum: number): number {
  return Math.min(Math.max(value, minimum), Math.max(minimum, maximum));
}

function browserWindowTitle(url: string | null): string {
  if (url === null) return "浏览器";
  try {
    return new URL(url).host || "浏览器";
  } catch {
    return "浏览器";
  }
}
