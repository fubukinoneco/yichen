import { Lock, Maximize2, Minimize2, Minus, RotateCw, Unlock, X } from "lucide-react";
import {
  Component,
  Activity as ReactActivity,
  type MouseEvent as ReactMouseEvent,
  type ReactNode,
  type PointerEvent as ReactPointerEvent,
  Suspense,
  lazy,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { createPortal } from "react-dom";
import { useComponentWorkbenchDock } from "../components/component-workbench-dock.js";

import type {
  ActivityContextEnvelope,
  ActivityObjectRef,
  IdentityAuthStatus,
  RuntimeModeStatus,
  WorkspacePageDeclaration,
} from "../../../../.tmp/yichen-contracts/index.js";
import { BrowserWindowView } from "../components/browser/browser-window-view.js";
import { BlankComponentSurface } from "../components/blank-component-page.js";
import { isComponentInstanceResourceCapacityError } from "../components/component-instance-resource-owner.js";
import { ComponentLocalBundleSurface } from "../components/component-local-bundle-surface.js";
import {
  type ComponentAppPresentationHost,
  createComponentPresentationPort,
} from "../components/component-presentation-port.js";
import { runComponentProjectionTransition } from "../components/component-projection-handoff.js";
import {
  ComponentRendererLoadError,
  resolveComponentRenderer,
} from "../components/component-renderer-registry.js";
import { RemoteForumView } from "../components/forum/remote-forum-view.js";
import { effectAttributes } from "../design/effects.js";
import { useInstanceWindowStyles } from "../design/instance-visual-style.js";
import { recordYichenDiagnostic } from "../diagnostics/yichen-diagnostics.js";
import { fixedModuleWindowDefinition, fixedModuleInstanceProjectionSupported, isNotebookModuleProjection, isMultimediaModuleProjection, sameModuleInstanceBinding } from "../modules/fixed-module-window-registry.js";
import { canRetryNotebookOpen, prepareNotebookProjectionHandoff, restoreNotebookInstance, getNotebookController, getNotebookRuntimeScopeVersion, notebookOpenFailureMessage, subscribeNotebookInstanceReopen, subscribeNotebookRuntimeScope } from "../modules/notebook/notebook-runtime.js";
import type { NotebookModuleInstanceProjection, NotebookInstancePresentation, MultimediaModuleInstanceProjection, MultimediaInstancePresentation, ModuleInstanceBinding, ModuleInstancePresentation } from "../modules/fixed-module-window-registry.js";
import { getDesktopMultimediaResourceCatalog, getMultimediaRuntimeScopeVersion, restoreDesktopMultimediaInstance, subscribeMultimediaRuntimeScope } from "../platform/multimedia-runtime.js";
import type { MultimediaResourceCatalog } from "../platform/multimedia-resource-catalog.js";
import { mediaResourceTarget } from "../platform/multimedia-resource-use.js";
import { createResourceUseCoordinator } from "../components/resources/resource-use-coordinator.js";
import type { MultimediaRuntime } from "../modules/multimedia/runtime.js";
import { PixelRoomWorkspaceSurface } from "../modules/pixel-room/index.js";
import type { WorldRoomPresentationPorts } from "../modules/pixel-room/pixel-room-workspace-surface.js";
import { publishNotification } from "../notifications/notification-center.js";
import { DesignWindow } from "../modules/conversation/design/design-window.js";
import { ConversationPageContext } from "../modules/conversation/conversation-contacts-resize.js";
import type { AuthenticatedServerRuntimeBundle } from "../platform/authenticated-server-runtime-bundle.js";
import { browserRuntime } from "../platform/browser-runtime.js";
import { componentRuntime } from "../platform/component-runtime.js";
import { remoteComponentRuntime } from "../platform/remote-component-runtime.js";
import type { ForumOwnerRuntimePort } from "../platform/forum-owner-runtime.js";
import type { WorkspaceCapabilityRuntimePort } from "../platform/remote-capability-runtime.js";
import { runtimeLifecycleHostEffectsForWindow } from "../windows/runtime-lifecycle-window-policy.js";
import {
  type ResizeDirection,
  resizeDirections,
  resizeRect,
} from "../windows/window-interaction.js";
import {
  magnetGuides,
  WINDOW_MAGNET_RELEASE_MS,
  windowOverlapsAny,
} from "../windows/window-layout.js";
import type {
  DesktopWindowRecord,
  WindowAction,
  WindowManagerState,
  WindowPresentation,
  WindowRect,
} from "../windows/window-state.js";
import {
  activeDesktopWindows,
  isDesignDesktopWindow,
  isWindowPresentationBlockedByLock,
  windowPresentation,
} from "../windows/window-state.js";
import type { AiConversationBindings } from "./ai-floating-layer.js";
import {
  type ContextMenuCommand,
  ContextMenuLayer,
  type ContextMenuState,
} from "./context-menu-layer.js";
import { ConversationWindowSurface } from "./conversation-window-surface.js";
import { LocalFilesView } from "../modules/local-files/local-files-view.js";
import { isLocalFilesWindow, type LocalFilesWindowSessions } from "../modules/local-files/local-files-window-sessions.js";
import type { LocalFileMediaSeed } from "../components/component-authoring-api.js";
import { componentLocalFileInputKey, type ComponentLocalFileInputs, type ConsumeLocalFileMediaSeed } from "../components/component-local-file-input.js";
import type { OpenLocalFileMedia } from "../platform/local-file-media.js";

const NotebookView = lazy(async () => ({ default: (await import("../modules/notebook/NotebookView.js")).NotebookView }));
const MultimediaSurface = lazy(async () => ({ default: (await import("../modules/multimedia/multimedia-surface.js")).MultimediaSurface }));

export type WindowViewStyleOption = Readonly<{
  viewportStyleId: string;
  styleProfileRef: string;
  label: string;
}>;

export type PixelRoomWindowPresentationPorts = Omit<
  WorldRoomPresentationPorts,
  "registerCloseGuard" | "renderConversation"
> &
  Readonly<{
    registerCloseGuard?: (
      windowKey: string,
      guard: () => boolean | Promise<boolean>,
    ) => () => void;
  }>;

type PointerInteraction = Readonly<{
  kind: "move" | "resize";
  direction: ResizeDirection | null;
  windowId: string;
  pointerId: number;
  captureTarget: HTMLElement;
  startX: number;
  startY: number;
  startRect: WindowRect;
  startedAt: number;
}>;

export function WindowLayer({
  manager,
  observeViewport = true,
  auth,
  modeStatus,
  workspacePage = null,
  dispatch,
  onRefreshWorkspaceProjection = async () => {},
  serverRuntimes,
  forumWorkspacePage = workspacePage,
  forumCapabilityRuntime = serverRuntimes.remoteCapability,
  forumOwnerRuntime = serverRuntimes.forumOwner,
  forumOwnerControlsEnabled = false,
  onRefreshForumProjection = onRefreshWorkspaceProjection,
  onActivitySelectionChange,
  onOpenFullPage,
  onOpenTransfers,
  localFilesSessions,
  onOpenLocalFileMedia,
  componentLocalFileInputs = {},
  onConsumeLocalFileMediaSeed,
  aiConversation = null,
  aiActivityContext = null,
  aiSurfaceActive = true,
  conversationPage = null,
  designSurfaceActive = true,
  suspendedWindowId = null,
  previewWindowId = null,
  onRequestWindowPresentation,
  viewStylesForWindow = () => [],
  pixelRoomPresentation,
}: Readonly<{
  manager: WindowManagerState;
  observeViewport?: boolean;
  auth: IdentityAuthStatus;
  modeStatus: RuntimeModeStatus;
  workspacePage?: WorkspacePageDeclaration | null;
  dispatch: (action: WindowAction) => void;
  onRefreshWorkspaceProjection?: (workspaceId: string) => Promise<void>;
  serverRuntimes: AuthenticatedServerRuntimeBundle;
  forumWorkspacePage?: WorkspacePageDeclaration | null;
  forumCapabilityRuntime?: WorkspaceCapabilityRuntimePort;
  forumOwnerRuntime?: ForumOwnerRuntimePort;
  forumOwnerControlsEnabled?: boolean;
  onRefreshForumProjection?: (workspaceId: string) => Promise<void>;
  onActivitySelectionChange: (
    surfaceId: string,
    selection: ActivityObjectRef | null,
  ) => void;
  onOpenFullPage: (windowId: string) => void | Promise<void>;
  onOpenTransfers?: (() => void) | undefined;
  localFilesSessions?: LocalFilesWindowSessions | undefined;
  onOpenLocalFileMedia?: OpenLocalFileMedia | undefined;
  componentLocalFileInputs?: ComponentLocalFileInputs;
  onConsumeLocalFileMediaSeed?: ConsumeLocalFileMediaSeed | undefined;
  aiConversation?: AiConversationBindings | null;
  aiActivityContext?: ActivityContextEnvelope | null;
  aiSurfaceActive?: boolean;
  conversationPage?: Readonly<{ windowId: string; host: HTMLDivElement | null }> | null;
  designSurfaceActive?: boolean;
  suspendedWindowId?: string | null;
  previewWindowId?: string | null;
  onRequestWindowPresentation: (
    windowId: string,
    presentation: WindowPresentation,
  ) => void | Promise<void>;
  viewStylesForWindow?: (
    window: DesktopWindowRecord,
  ) => ReadonlyArray<WindowViewStyleOption>;
  pixelRoomPresentation?: PixelRoomWindowPresentationPorts;
}>) {
  const layerRef = useRef<HTMLDivElement>(null);
  const interaction = useRef<PointerInteraction | null>(null);
  const magnetReleaseTimer = useRef<number | null>(null);
  const [activePointerInteraction, setActivePointerInteraction] = useState<
    PointerInteraction["kind"] | null
  >(null);
  const [magnetReleasedWindowId, setMagnetReleasedWindowId] = useState<
    string | null
  >(null);
  const [refreshRevision, setRefreshRevision] = useState<
    Readonly<Record<string, number>>
  >({});
  const [editContextMenu, setEditContextMenu] =
    useState<ContextMenuState | null>(null);
  const [catalogStyles, setCatalogStyles] = useState<
    Readonly<
      Record<
        string,
        ReadonlyArray<{
          viewportStyleId: string;
          styleProfileRef: string;
          label: string;
          supportedViewIds: ReadonlyArray<string>;
        }>
      >
    >
  >({});
  const designWorkspaceId = manager.perDesktopHostWindow && auth.phase === "authenticated" && auth.person_id != null &&
    modeStatus.capability_policy.desktop_workspace && workspacePage?.kind === "local_personal" &&
    workspacePage.workspace_id === auth.personal_workspace_id ? workspacePage.workspace_id : null;
  const visibleWindows = activeDesktopWindows(manager).filter(
    (window) => designWorkspaceId !== null || !isDesignDesktopWindow(window),
  );
  const styledWindows = activeDesktopWindows(manager, true).filter(
    (window) => windowPresentation(window) !== "closed",
  );
  const instanceWindowStyles = useInstanceWindowStyles(
    auth.person_id ?? null,
    styledWindows,
  );
  const componentCatalogKey = [
    ...new Set(
      visibleWindows
        .filter((window) => window.kind === "component_view")
        .map((window) =>
          window.kind === "component_view" ? window.componentId : "",
        ),
    ),
  ]
    .sort()
    .join(":");

  useEffect(() => {
    if (componentCatalogKey.length === 0) return;
    let active = true;
    void componentRuntime
      .catalog()
      .then((catalog) => {
        if (!active) return;
        setCatalogStyles(
          Object.fromEntries(
            catalog.components.map((component) => [
              component.component_id,
              component.viewport_styles.map((style) => ({
                viewportStyleId: style.viewport_style_id,
                styleProfileRef: style.style_profile_ref,
                label: style.display_name,
                supportedViewIds: style.supported_view_ids,
              })),
            ]),
          ),
        );
      })
      .catch(() => {});
    return () => {
      active = false;
    };
  }, [componentCatalogKey]);

  function stylesForWindow(
    window: DesktopWindowRecord,
  ): ReadonlyArray<WindowViewStyleOption> {
    const supplied = viewStylesForWindow(window);
    if (supplied.length > 0 || window.kind !== "component_view") {
      return supplied;
    }
    return (catalogStyles[window.componentId] ?? [])
      .filter((style) => style.supportedViewIds.includes(window.viewId))
      .map(({ supportedViewIds: _supportedViewIds, ...style }) => style);
  }

  async function changeComponentStyle(
    window: Extract<DesktopWindowRecord, { kind: "component_view" }>,
    style: WindowViewStyleOption,
  ) {
    try {
      const binding = await runComponentProjectionTransition(
        window.componentId,
        window.instanceId,
        async () => {
          const instances = await componentRuntime.list();
          const instance = instances.instances.find(
            (candidate) => candidate.instance_id === window.instanceId,
          );
          if (instance === undefined) {
            throw new Error("component instance missing");
          }
          return componentRuntime.activate(
            instance.instance_id,
            instance.revision,
            window.viewId,
            window.desktopId,
            style.viewportStyleId,
          );
        },
        { preserveInstanceResources: true, reason: "style_change" },
      );
      dispatch({
        type: "window.component_rebound",
        windowId: window.id,
        binding,
      });
    } catch {
      // The handoff/runtime diagnostics adapter owns the user notification.
    }
  }

  async function refreshWindowContent(window: DesktopWindowRecord) {
    if (window.kind === "fixed_module" && window.contextRef === "system.notebook" && window.moduleInstance !== undefined) {
      try { await prepareNotebookProjectionHandoff(window.moduleInstance.instanceId); }
      catch { return; }
    }
    if (isLocalFilesWindow(window) && localFilesSessions !== undefined) {
      await localFilesSessions.find(window.id)?.controller.refresh();
      return;
    }
    if (window.kind === "browser") {
      await browserRuntime.refresh(window.contextRef).catch(() =>
        publishNotification({
          source: "浏览器",
          message: "网页刷新失败，请稍后重试",
          level: "error",
        }),
      );
      return;
    }
    if (window.kind === "component_view") {
      try {
        await runComponentProjectionTransition(
          window.componentId,
          window.instanceId,
          () => {
            setRefreshRevision((current) => ({
              ...current,
              [window.id]: (current[window.id] ?? 0) + 1,
            }));
          },
          { preserveInstanceResources: true, reason: "refresh" },
        );
      } catch {
        // The handoff diagnostics adapter owns the user notification.
      }
      return;
    }
    const refreshKey = isDesignDesktopWindow(window) ? JSON.stringify([window.desktopId, window.id]) : window.id;
    setRefreshRevision((current) => ({
      ...current,
      [refreshKey]: (current[refreshKey] ?? 0) + 1,
    }));
  }

  async function requestWindowPresentation(
    window: DesktopWindowRecord,
    presentation: "minimized" | "closed",
  ) {
    if (
      manager.layoutMode !== "editing" &&
      isWindowPresentationBlockedByLock(window, presentation)
    ) {
      publishNotification({
        source: "桌面视窗",
        message: "请先解锁",
        level: "warning",
      });
      return;
    }
    await onRequestWindowPresentation(window.id, presentation);
  }

  const { activeDesktopId, layoutEpoch } = manager;
  useLayoutEffect(() => {
    const layer = layerRef.current;
    if (!observeViewport || layer === null) return;
    let current = true;
    const publishViewport = () => {
      if (!current || layer.clientWidth < 240 || layer.clientHeight < 160) return;
      dispatch({
        type: "window.viewport_changed",
        viewport: { width: layer.clientWidth, height: layer.clientHeight },
        scope: { desktopId: activeDesktopId, layoutEpoch },
      });
    };
    publishViewport();
    const observer = new ResizeObserver(publishViewport);
    observer.observe(layer);
    return () => {
      current = false;
      observer.disconnect();
    };
  }, [activeDesktopId, dispatch, layoutEpoch, observeViewport]);

  useEffect(
    () => () => {
      const current = interaction.current;
      interaction.current = null;
      if (current?.captureTarget.hasPointerCapture(current.pointerId)) {
        current.captureTarget.releasePointerCapture(current.pointerId);
      }
      if (magnetReleaseTimer.current !== null) {
        globalThis.window.clearTimeout(magnetReleaseTimer.current);
      }
    },
    [],
  );

  function beginInteraction(
    event: ReactPointerEvent<HTMLElement>,
    window: DesktopWindowRecord,
    kind: PointerInteraction["kind"],
    direction: ResizeDirection | null,
  ) {
    const editing = manager.layoutMode === "editing";
    if (event.button !== 0 || window.maximized || (!editing && window.locked))
      return;
    const fullscreen = event.currentTarget.ownerDocument.fullscreenElement;
    if (fullscreen?.contains(event.currentTarget)) return;
    if (interaction.current !== null) return;
    event.preventDefault();
    event.stopPropagation();
    try {
      event.currentTarget.setPointerCapture(event.pointerId);
    } catch {
      return;
    }
    interaction.current = {
      kind,
      direction,
      windowId: window.id,
      pointerId: event.pointerId,
      captureTarget: event.currentTarget,
      startX: event.clientX,
      startY: event.clientY,
      startRect: window.rect,
      startedAt: performance.now(),
    };
    setActivePointerInteraction(kind);
    if (magnetReleaseTimer.current !== null) {
      globalThis.window.clearTimeout(magnetReleaseTimer.current);
    }
    setMagnetReleasedWindowId(null);
    if (editing && manager.layoutStrategy === "magnetic") {
      magnetReleaseTimer.current = globalThis.window.setTimeout(() => {
        setMagnetReleasedWindowId(window.id);
      }, WINDOW_MAGNET_RELEASE_MS);
    }
    dispatch({ type: "window.focus", windowId: window.id });
  }

  function continueInteraction(event: ReactPointerEvent<HTMLElement>) {
    const current = interaction.current;
    if (current === null || current.pointerId !== event.pointerId) return;
    event.preventDefault();
    event.stopPropagation();
    const deltaX = event.clientX - current.startX;
    const deltaY = event.clientY - current.startY;
    if (current.kind === "move") {
      const rect = {
        ...current.startRect,
        x: current.startRect.x + deltaX,
        y: current.startRect.y + deltaY,
      };
      if (
        manager.layoutMode === "editing" &&
        manager.layoutStrategy === "magnetic" &&
        performance.now() - current.startedAt < WINDOW_MAGNET_RELEASE_MS &&
        windowOverlapsAny(rect, current.windowId, visibleWindows)
      ) {
        return;
      }
      dispatch({
        type: "window.move",
        windowId: current.windowId,
        x: current.startRect.x + deltaX,
        y: current.startRect.y + deltaY,
      });
      return;
    }
    const window = visibleWindows.find((item) => item.id === current.windowId);
    if (window === undefined || current.direction === null) return;
    const rect = resizeRect(
      current.startRect,
      current.direction,
      deltaX,
      deltaY,
      window.minWidth,
      window.minHeight,
      manager.viewport.width,
      manager.viewport.height,
    );
    if (
      manager.layoutMode === "editing" &&
      manager.layoutStrategy === "magnetic" &&
      performance.now() - current.startedAt < WINDOW_MAGNET_RELEASE_MS &&
      windowOverlapsAny(rect, current.windowId, visibleWindows)
    ) {
      return;
    }
    dispatch({
      type: "window.resize",
      windowId: current.windowId,
      rect,
    });
  }

  function clearInteraction(pointerId: number, commit: boolean) {
    const current = interaction.current;
    if (current === null || current.pointerId !== pointerId) return null;
    interaction.current = null;
    setActivePointerInteraction(null);
    if (magnetReleaseTimer.current !== null) {
      globalThis.window.clearTimeout(magnetReleaseTimer.current);
      magnetReleaseTimer.current = null;
    }
    setMagnetReleasedWindowId(null);
    if (commit) {
      dispatch({
        type: "window.snap_commit",
        windowId: current.windowId,
        direction: current.direction,
      });
    }
    return current;
  }

  function endInteraction(event: ReactPointerEvent<HTMLElement>) {
    const current = clearInteraction(event.pointerId, true);
    if (current === null) return;
    event.preventDefault();
    event.stopPropagation();
    if (current.captureTarget.hasPointerCapture(event.pointerId)) {
      current.captureTarget.releasePointerCapture(event.pointerId);
    }
  }

  function cancelInteraction(event: ReactPointerEvent<HTMLElement>) {
    const current = clearInteraction(event.pointerId, false);
    if (current === null) return;
    event.stopPropagation();
    if (current.captureTarget.hasPointerCapture(event.pointerId)) {
      current.captureTarget.releasePointerCapture(event.pointerId);
    }
  }

  function showEditContextMenu(
    event: ReactMouseEvent<HTMLElement>,
    window: DesktopWindowRecord,
  ) {
    if (manager.layoutMode !== "editing") return;
    event.preventDefault();
    event.stopPropagation();
    const alternatives =
      window.kind === "component_view"
        ? stylesForWindow(window).filter(
            (style) => style.viewportStyleId !== window.viewportStyleId,
          )
        : [];
    const moduleStyles = window.kind === "fixed_module" && window.moduleInstance !== undefined
      ? fixedModuleWindowDefinition(window.contextRef)?.instanceProjection?.styles.filter(style => style.id !== window.moduleInstance?.presentation) ?? [] : [];
    const styleCommands: ContextMenuCommand[] = moduleStyles.length > 0
      ? moduleStyles.map(style => ({
          commandId: `window.${window.id}.module-style.${style.id}`,
          label: `更换视窗样式：${style.label}${modulePresentationAvailability(window, style.id).available ? "" : "（当前文档不可用）"}`,
          disabled: !modulePresentationAvailability(window, style.id).available,
          run: () => { void requestModulePresentation(window, style.id); },
        })) :
      alternatives.length === 0
        ? [
            {
              commandId: `window.${window.id}.style.unavailable`,
              label: "更换视窗样式（暂无其他样式）",
              disabled: true,
              run: () => {},
            },
          ]
        : alternatives.map((style) => ({
            commandId: `window.${window.id}.style.${style.styleProfileRef}`,
            label: `更换视窗样式：${style.label}`,
            run: () => {
              if (window.kind === "component_view") {
                void changeComponentStyle(window, style);
              }
            },
          }));
    const estimatedHeight = (2 + styleCommands.length) * 34 + 12;
    const viewport = event.currentTarget.ownerDocument.documentElement;
    dispatch({ type: "window.focus", windowId: window.id });
    setEditContextMenu({
      x: Math.max(8, Math.min(event.clientX, viewport.clientWidth - 232)),
      y: Math.max(
        8,
        Math.min(event.clientY, viewport.clientHeight - estimatedHeight),
      ),
      label: `${window.title}视窗菜单`,
      commands: [
        {
          commandId: `window.${window.id}.close`,
          label: "关闭视窗",
          run: () => void requestWindowPresentation(window, "closed"),
        },
        ...(!windowSupportsFullPage(window)
          ? []
          : [
              {
                commandId: `window.${window.id}.full-page`,
                label: "打开完整子页面",
                run: () => onOpenFullPage(window.id),
              },
            ]),
        ...styleCommands,
      ],
    });
  }

  async function requestModulePresentation(window: DesktopWindowRecord, presentation: ModuleInstancePresentation) {
    const availability = modulePresentationAvailability(window, presentation);
    if (!availability.available) {
      publishNotification({ source: window.title, message: availability.reason ?? "当前内容不支持此视窗样式。", level: "info" });
      return;
    }
    if (window.kind !== "fixed_module" || window.moduleInstance === undefined) return;
    if (window.contextRef === "system.notebook") {
      try { await prepareNotebookProjectionHandoff(window.moduleInstance.instanceId); }
      catch { return; }
    }
    dispatch({ type: "window.module_style_changed", windowId: window.id, presentation });
  }

  const dock = useComponentWorkbenchDock()?.target;
  const dockedWindowId = dock === undefined || dock === null ? null : manager.windows.find((window) =>
    window.kind === "component_view" && window.instanceId === dock.instanceId && window.desktopId === manager.activeDesktopId &&
    window.transientComponentProjection === undefined && windowPresentation(window) === "desktop")?.id ?? null;
  return (
    <div
      className="window-layer"
      data-layout-mode={manager.layoutMode}
      data-active-desktop-id={manager.activeDesktopId}
      data-pointer-interaction={activePointerInteraction ?? "none"}
      ref={layerRef}
    >
      {manager.layoutMode === "editing" && manager.layoutStrategy === "magnetic"
        ? magnetGuides(visibleWindows).map((guide) => (
            <div
              key={guide.id}
              className="window-magnet-guide"
              data-orientation={guide.orientation}
              style={{
                left: guide.x,
                top: guide.y,
                width: guide.width,
                height: guide.height,
              }}
            />
          ))
        : null}
      {manager.windows.map((window) => {
        const presentation = windowPresentation(window);
        const designWindow = isDesignDesktopWindow(window);
        if (designWindow && (designWorkspaceId === null ||
          (presentation === "closed" && manager.layoutMode !== "editing"))) return null;
        const pixelRoomWindow =
          window.kind === "fixed_module" &&
          fixedModuleWindowDefinition(window.contextRef)?.rendererId ===
            "pixel_room";
        // Closed room views are removed, not retained inside a hidden Activity.
        const localFilesWindow = isLocalFilesWindow(window);
        const instanceModuleWindow = window.kind === "fixed_module" && window.moduleInstance !== undefined;
        if ((pixelRoomWindow || localFilesWindow || instanceModuleWindow) && presentation === "closed") return null;
        const onActiveDesktop = window.desktopId === manager.activeDesktopId;
        const page = onActiveDesktop && window.kind === "ai_conversation" &&
          conversationPage?.windowId === window.id ? conversationPage : null;
        const previewed =
          onActiveDesktop &&
          presentation === "minimized" &&
          previewWindowId === window.id;
        const previewScale = previewed
          ? Math.min(1, 440 / window.rect.width, 320 / window.rect.height)
          : 1;
        const hostEffects = runtimeLifecycleHostEffectsForWindow(
          window,
          manager.activeDesktopId,
        );
        const docked = dockedWindowId === window.id && dock !== null && dock !== undefined;
        const projection = (
          <ReactActivity
            key={`${window.desktopId}:${window.id}`}
            mode={hostEffects === "connected" ? "visible" : "hidden"}
          >
            <section
              className="desktop-window"
              data-active={
                onActiveDesktop &&
                presentation === "desktop" &&
                manager.activeWindowId === window.id
              }
              data-window-id={window.id}
              data-window-z={window.zIndex}
              data-window-kind={window.kind}
              data-design-window={designWindow || undefined}
              data-window-active-desktop={onActiveDesktop}
              data-window-presentation={presentation}
              data-window-preview={previewed}
              data-window-host-effects={hostEffects}
              data-workbench-docked={docked ? "true" : undefined}
              data-maximized={window.maximized}
              data-locked={window.locked}
              data-magnet-released={magnetReleasedWindowId === window.id}
              style={{
                left: previewed
                  ? Math.max(
                      12,
                      manager.viewport.width -
                        window.rect.width * previewScale -
                        16,
                    )
                  : window.rect.x,
                top: previewed ? 12 : window.rect.y,
                width: window.rect.width,
                height: window.rect.height,
                zIndex: previewed ? 20_000 : window.zIndex,
                transform: previewed ? `scale(${previewScale})` : undefined,
                transformOrigin: previewed ? "top left" : undefined,
                ...instanceWindowStyles[window.id]?.frame,
              }}
              aria-label={window.title}
              aria-hidden={presentation !== "desktop"}
              {...effectAttributes("corner_pop")}
              onContextMenu={(event) => showEditContextMenu(event, window)}
              onPointerDown={() =>
                dispatch({ type: "window.focus", windowId: window.id })
              }
              onKeyDown={designWindow ? (event) => {
                if (event.key !== "Escape" || event.defaultPrevented || !window.maximized ||
                  event.currentTarget.ownerDocument.fullscreenElement === event.currentTarget) return;
                event.preventDefault();
                event.stopPropagation();
                dispatch({ type: "window.maximized_changed", windowId: window.id, maximized: false });
              } : undefined}
            >
              <header className="window-titlebar">
                <button
                  type="button"
                  className="window-title-drag-area"
                  aria-label={`移动窗口：${window.title}`}
                  disabled={docked}
                  onPointerDown={(event) =>
                    beginInteraction(event, window, "move", null)
                  }
                  onPointerMove={continueInteraction}
                  onPointerUp={endInteraction}
                  onPointerCancel={cancelInteraction}
                  onLostPointerCapture={cancelInteraction}
                  onDoubleClick={designWindow ? (event) => {
                    if (manager.layoutMode === "editing" ||
                      event.currentTarget.ownerDocument.fullscreenElement?.contains(event.currentTarget)) return;
                    dispatch({ type: "window.maximized_changed", windowId: window.id, maximized: !window.maximized });
                  } : undefined}
                  {...effectAttributes("press_feedback")}
                >
                  <span>{window.title}</span>
                </button>
                <div
                  className="window-controls"
                  onPointerDown={(event) => event.stopPropagation()}
                >
                  <button
                    type="button"
                    aria-label="刷新视窗内容"
                    title="刷新"
                    disabled={designWindow && manager.layoutMode === "editing"}
                    onClick={() => void refreshWindowContent(window)}
                    {...effectAttributes("press_feedback")}
                  >
                    <RotateCw size={14} aria-hidden="true" />
                  </button>
                  {instanceModuleWindow && window.kind === "fixed_module" ? (
                    <select aria-label="视窗样式" title="视窗样式" value={window.moduleInstance?.presentation}
                      style={{ width: 90, height: 33, border: 0, borderRadius: 0, background: "var(--window-frame-title-active-surface)", color: "var(--color-text-primary)", font: "inherit", fontSize: 12 }}
                      onChange={event => {
                        const style = fixedModuleWindowDefinition(window.contextRef)?.instanceProjection?.styles.find(style => style.id === event.currentTarget.value);
                        if (style !== undefined) void requestModulePresentation(window, style.id);
                      }}>
                      {fixedModuleWindowDefinition(window.contextRef)?.instanceProjection?.styles.map(style => {
                        const availability = modulePresentationAvailability(window, style.id);
                        return <option key={style.id} value={style.id} disabled={!availability.available} title={availability.reason}>{style.label}</option>;
                      })}
                    </select>
                  ) : null}
                  {docked || !windowSupportsFullPage(window) ? null : (
                    <button
                      type="button"
                      aria-label="打开完整页面"
                      title="打开完整页面"
                      onClick={() => void onOpenFullPage(window.id)}
                      {...effectAttributes("press_feedback")}
                    >
                      <Maximize2 size={14} aria-hidden="true" />
                    </button>
                  )}
                  {designWindow && (
                    <button type="button" className="window-app-fullscreen"
                      aria-label={window.maximized ? "还原窗口" : "软件内全屏"}
                      title={window.maximized ? "还原窗口" : "软件内全屏"}
                      aria-pressed={window.maximized}
                      disabled={manager.layoutMode === "editing"}
                      onClick={() => dispatch({ type: "window.maximized_changed", windowId: window.id, maximized: !window.maximized })}
                      {...effectAttributes("press_feedback")}>
                      {window.maximized ? <Minimize2 size={14} aria-hidden="true" /> : <Maximize2 size={14} aria-hidden="true" />}
                    </button>
                  )}
                  <button
                    type="button"
                    aria-label={window.locked ? "解锁视窗" : "锁定视窗"}
                    title={window.locked ? "解锁" : "锁定"}
                  disabled={manager.layoutMode === "editing" || docked}
                    aria-pressed={window.locked}
                    onClick={() =>
                      dispatch({
                        type: "window.lock_toggled",
                        windowId: window.id,
                      })
                    }
                    {...effectAttributes("press_feedback")}
                  >
                    {window.locked ? (
                      <Lock size={14} aria-hidden="true" />
                    ) : (
                      <Unlock size={14} aria-hidden="true" />
                    )}
                  </button>
                  <button
                    type="button"
                    aria-label="最小化窗口"
                    title="最小化"
                    disabled={manager.layoutMode === "editing"}
                    onClick={() =>
                      void requestWindowPresentation(window, "minimized")
                    }
                    {...effectAttributes("press_feedback")}
                  >
                    <Minus size={16} aria-hidden="true" />
                  </button>
                  <button
                    type="button"
                    aria-label="关闭窗口"
                    title="关闭"
                    onClick={() =>
                      void requestWindowPresentation(window, "closed")
                    }
                    {...effectAttributes("press_feedback")}
                  >
                    <X size={16} aria-hidden="true" />
                  </button>
                </div>
              </header>
              <div
                className="window-content"
                style={instanceWindowStyles[window.id]?.surface}
                data-visual-scope={
                  instanceWindowStyles[window.id]?.scope ?? "system"
                }
                data-content-suspended={suspendedWindowId === window.id}
                inert={
                  manager.layoutMode === "editing" ||
                  !onActiveDesktop ||
                  presentation !== "desktop"
                }
                key={`${window.id}:${
                  designWindow ? "design" : window.kind === "component_view"
                    ? `${window.viewId}:${window.viewportStyleId}:${window.styleProfileRef}:${
                        refreshRevision[window.id] ?? 0
                      }`
                    : (refreshRevision[window.id] ?? 0)
                }`}
              >
                <ReactActivity
                  mode={suspendedWindowId === window.id ? "hidden" : "visible"}
                >
                  {designWindow && designWorkspaceId !== null ? (
                    <DesignWindow key={JSON.stringify([auth.person_id, designWorkspaceId])}
                      workspaceId={designWorkspaceId}
                      appFullscreen={window.maximized}
                      refreshRevision={refreshRevision[JSON.stringify([window.desktopId, window.id])] ?? 0}
                      active={designSurfaceActive && manager.layoutMode !== "editing" &&
                        onActiveDesktop && presentation === "desktop"} />
                  ) : instanceModuleWindow && (!onActiveDesktop || presentation !== "desktop" || suspendedWindowId === window.id) ? null :
                    localFilesWindow && suspendedWindowId === window.id ? null : pixelRoomWindow &&
                  (!aiSurfaceActive ||
                    !onActiveDesktop ||
                    (presentation !== "desktop" && !previewed) ||
                    suspendedWindowId === window.id) ? null : (
                    <WindowContentHost
                      window={window}
                      onModuleTitleChange={(title) => {
                        if (window.kind === "fixed_module" && window.moduleInstance !== undefined) dispatch({ type: "window.module_instance_named", moduleId: window.contextRef, instanceId: window.moduleInstance.instanceId, title });
                      }}
                      onModuleBindingChange={binding => {
                        if (window.kind === "fixed_module" && window.moduleInstance !== undefined) dispatch({ type: "window.module_instance_bound", moduleId: window.contextRef, instanceId: window.moduleInstance.instanceId, binding });
                      }}
                      onModulePresentationChange={presentation => requestModulePresentation(window, presentation)}
                      onOpenTransfers={onOpenTransfers}
                      localFilesSessions={localFilesSessions}
                      onOpenLocalFileMedia={onOpenLocalFileMedia}
                      componentLocalFileInputs={componentLocalFileInputs}
                      onConsumeLocalFileMediaSeed={onConsumeLocalFileMediaSeed}
                      auth={auth}
                      modeStatus={modeStatus}
                      workspacePage={workspacePage}
                      onRefreshWorkspaceProjection={
                        onRefreshWorkspaceProjection
                      }
                      forumWorkspacePage={forumWorkspacePage}
                      forumCapabilityRuntime={forumCapabilityRuntime}
                      {...(forumOwnerRuntime === undefined
                        ? {}
                        : { forumOwnerRuntime })}
                      serverRuntimes={serverRuntimes}
                      forumOwnerControlsEnabled={forumOwnerControlsEnabled}
                      onRefreshForumProjection={onRefreshForumProjection}
                      onActivitySelectionChange={onActivitySelectionChange}
                      componentPresentationHost={{
                        hostKind: "window",
                        appContentFullscreen: false,
                        setAppContentFullscreen: (fullscreen) =>
                          fullscreen
                            ? Promise.resolve(onOpenFullPage(window.id))
                            : Promise.resolve(),
                      }}
                      aiConversation={aiConversation}
                      aiActivityContext={aiActivityContext}
                      conversationPageHost={page?.host ?? null}
                      {...(pixelRoomPresentation === undefined
                        ? {}
                        : { pixelRoomPresentation })}
                      active={
                        window.kind === "ai_conversation"
                          ? (aiSurfaceActive || page !== null) &&
                            onActiveDesktop &&
                            (presentation === "desktop" || previewed)
                          : pixelRoomWindow
                            ? onActiveDesktop &&
                              (presentation === "desktop" || previewed)
                            : true
                      }
                      onBrowserFocus={() =>
                        dispatch({ type: "window.focus", windowId: window.id })
                      }
                      onBrowserSnapshotChange={(url, title) =>
                        dispatch({
                          type: "window.browser_updated",
                          windowId: window.id,
                          url,
                          title,
                        })
                      }
                      browserOpacityPercent={
                        instanceWindowStyles[window.id]?.opacityPercent ?? 100
                      }
                    />
                  )}
                </ReactActivity>
              </div>
              {manager.layoutMode === "editing" ? (
                <div
                  className="window-edit-drag-shield"
                  title={`拖动视窗：${window.title}`}
                  onPointerDown={(event) =>
                    beginInteraction(event, window, "move", null)
                  }
                  onPointerMove={continueInteraction}
                  onPointerUp={endInteraction}
                  onPointerCancel={cancelInteraction}
                  onLostPointerCapture={cancelInteraction}
                />
              ) : null}
              {docked || window.maximized ||
              !window.resizable ||
              (manager.layoutMode !== "editing" && window.locked)
                ? null
                : resizeDirections.map((direction) => (
                    <div
                      key={direction}
                      className={`window-resize-handle resize-${direction}`}
                      onPointerDown={(event) =>
                        beginInteraction(event, window, "resize", direction)
                      }
                      onPointerMove={continueInteraction}
                      onPointerUp={endInteraction}
                      onPointerCancel={cancelInteraction}
                      onLostPointerCapture={cancelInteraction}
                    />
                  ))}
            </section>
          </ReactActivity>
        );
        return docked ? createPortal(projection, dock.element, window.id) : projection;
      })}
      {editContextMenu === null ? null : (
        <ContextMenuLayer
          state={editContextMenu}
          onClose={() => setEditContextMenu(null)}
        />
      )}
    </div>
  );
}

// Moving a single portal container keeps the selected chat, drafts and live
// subscriptions mounted when the desktop is made inert behind the full page.
function ConversationProjection({ page, children }: Readonly<{
  page: HTMLDivElement | null;
  children: ReactNode;
}>) {
  const slot = useRef<HTMLDivElement>(null);
  const [host] = useState(() => {
    if (typeof document === "undefined") return null;
    const element = document.createElement("div");
    element.className = "ai-conversation-window-slot";
    return element;
  });
  useLayoutEffect(() => {
    if (!host) return;
    (page ?? slot.current)?.appendChild(host);
    return () => host.remove();
  }, [host, page]);
  return <div ref={slot} className="ai-conversation-window-slot">
    <ConversationPageContext value={page !== null}>
      {host === null ? children : createPortal(children, host)}
    </ConversationPageContext>
  </div>;
}

export function WindowContentHost({
  window,
  auth,
  modeStatus,
  workspacePage = null,
  onRefreshWorkspaceProjection = async () => {},
  serverRuntimes,
  onOpenTransfers,
  localFilesSessions,
  onOpenLocalFileMedia,
  componentLocalFileInputs = {},
  onConsumeLocalFileMediaSeed,
  forumWorkspacePage = workspacePage,
  forumCapabilityRuntime = serverRuntimes.remoteCapability,
  forumOwnerRuntime = serverRuntimes.forumOwner,
  forumOwnerControlsEnabled = false,
  onRefreshForumProjection = onRefreshWorkspaceProjection,
  onActivitySelectionChange,
  componentPresentationHost = UNAVAILABLE_COMPONENT_PRESENTATION_HOST,
  aiConversation = null,
  aiActivityContext = null,
  conversationPageHost = null,
  active = true,
  onBrowserFocus,
  onBrowserSnapshotChange,
  browserOpacityPercent,
  pixelRoomPresentation,
  onModuleTitleChange,
  onModuleBindingChange,
  onModulePresentationChange,
}: Readonly<{
  window: DesktopWindowRecord;
  auth: IdentityAuthStatus;
  modeStatus: RuntimeModeStatus;
  workspacePage?: WorkspacePageDeclaration | null;
  onRefreshWorkspaceProjection?: (workspaceId: string) => Promise<void>;
  serverRuntimes: AuthenticatedServerRuntimeBundle;
  onOpenTransfers?: (() => void) | undefined;
  localFilesSessions?: LocalFilesWindowSessions | undefined;
  onOpenLocalFileMedia?: OpenLocalFileMedia | undefined;
  componentLocalFileInputs?: ComponentLocalFileInputs;
  onConsumeLocalFileMediaSeed?: ConsumeLocalFileMediaSeed | undefined;
  forumWorkspacePage?: WorkspacePageDeclaration | null;
  forumCapabilityRuntime?: WorkspaceCapabilityRuntimePort;
  forumOwnerRuntime?: ForumOwnerRuntimePort;
  forumOwnerControlsEnabled?: boolean;
  onRefreshForumProjection?: (workspaceId: string) => Promise<void>;
  onActivitySelectionChange: (
    surfaceId: string,
    selection: ActivityObjectRef | null,
  ) => void;
  componentPresentationHost?: ComponentAppPresentationHost;
  aiConversation?: AiConversationBindings | null;
  aiActivityContext?: ActivityContextEnvelope | null;
  conversationPageHost?: HTMLDivElement | null;
  active?: boolean;
  onBrowserFocus?: () => void;
  onBrowserSnapshotChange?: (url: string | null, title: string) => void;
  browserOpacityPercent: number;
  pixelRoomPresentation?: PixelRoomWindowPresentationPorts;
  onModuleTitleChange?: (title: string) => void;
  onModuleBindingChange?: (binding: ModuleInstanceBinding) => void;
  onModulePresentationChange?: (presentation: ModuleInstancePresentation) => void | Promise<void>;
}>) {
  const roomContext = useRef({
    auth,
    modeStatus,
    aiConversation,
    aiActivityContext,
    serverRuntimes,
    workspacePage,
    active,
  });
  roomContext.current = {
    auth,
    modeStatus,
    aiConversation,
    aiActivityContext,
    serverRuntimes,
    workspacePage,
    active,
  };
  const renderRoomConversation = useCallback<
    NonNullable<WorldRoomPresentationPorts["renderConversation"]>
  >((onProjectionTarget, ownership, visible = true) => {
    const context = roomContext.current;
    if (
      context.aiConversation === null ||
      context.aiActivityContext === null ||
      context.workspacePage == null
    )
      return null;
    return (
      <ConversationWindowSurface
        presentation="contacts"
        active={context.active && visible}
        aiConversation={context.aiConversation}
        aiActivityContext={context.aiActivityContext}
        modeStatus={context.modeStatus}
        serverRuntimes={context.serverRuntimes}
        workspacePage={context.workspacePage}
        onProjectionTarget={onProjectionTarget}
        {...(ownership !== undefined
          ? { visibleMessageOwnership: ownership }
          : context.workspacePage.kind === "local_personal" &&
              context.auth.person_id != null
            ? {
                visibleMessageOwnership: {
                  viewerOwnerId: context.auth.person_id,
                  selfAuthorId: "owner",
                  assistantAuthorId: "beichen",
                },
              }
            : {})}
      />
    );
  }, []);
  const registerRoomGuard = pixelRoomPresentation?.registerCloseGuard;
  const registerCloseGuard = useCallback(
    (guard: () => boolean | Promise<boolean>) =>
      registerRoomGuard?.(`${window.desktopId}:${window.id}`, guard) ??
      (() => undefined),
    [registerRoomGuard, window.desktopId, window.id],
  );
  const roomPresentation = useMemo<WorldRoomPresentationPorts>(() => {
    const { registerCloseGuard: registerWindowGuard, ...presentation } =
      pixelRoomPresentation ?? {};
    return {
      ...presentation,
      renderConversation: renderRoomConversation,
      ...(registerWindowGuard === undefined ? {} : { registerCloseGuard }),
    };
  }, [pixelRoomPresentation, registerCloseGuard, renderRoomConversation]);
  if (window.kind === "workspace_summary") {
    return (
      <WorkspaceSummary auth={auth} modeStatus={modeStatus} window={window} />
    );
  }
  if (window.kind === "component_view") {
    const remote = remoteComponentRuntime.isRemoteInstance(window.instanceId);
    if (remote || (workspacePage && workspacePage.kind !== "local_personal")) {
      const target = window.renderTarget;
      const renderer = target.kind === "host_builtin" ? resolveComponentRenderer(target.renderer_id) : null;
      const offered = workspacePage && workspacePage.kind !== "local_personal" &&
        workspacePage.components.some(slot => slot.component_id === window.componentId &&
          slot.availability === "available" && slot.service_mode === "workspace_service");
      if (!remote || !offered || renderer?.metadata.featureId !== window.componentId) {
        return <ComponentRendererState kind="error" window={window}
          rendererRef={target.kind === "host_builtin" ? target.renderer_id : window.componentId}
          label="远程视图不可用" detail="此设备不支持该远程视图；其他组件仍可使用" />;
      }
    }
    return (
      <ComponentViewHost
        window={window}
        workspaceId={workspacePage?.workspace_id ?? null}
        sourcePersonId={auth.person_id ?? null}
        localPersonalView={auth.phase === "authenticated" && auth.person_id != null &&
          workspacePage?.kind === "local_personal" && workspacePage.workspace_id === auth.personal_workspace_id}
        presentationHost={componentPresentationHost}
        localFileMediaSeed={workspacePage?.kind === "local_personal"
          ? componentLocalFileInputs[componentLocalFileInputKey(window.componentId, window.instanceId)] ?? null : null}
        onLocalFileMediaSeedConsumed={seed => onConsumeLocalFileMediaSeed?.(window.componentId, window.instanceId, seed)}
        onActivitySelectionChange={(selection) =>
          onActivitySelectionChange(`window:${window.id}`, selection)
        }
      />
    );
  }
  if (window.kind === "ai_conversation") {
    return aiConversation === null ||
      aiActivityContext === null ||
      workspacePage === null ||
      workspacePage === undefined ? (
      <div className="ai-conversation-window-slot" data-unavailable="true" />
    ) : (
      <ConversationProjection page={conversationPageHost}>
        <ConversationWindowSurface
          active={active}
          nativeBrowserAvailable={auth.phase === "authenticated" && auth.person_id != null &&
            workspacePage.kind === "local_personal" && workspacePage.workspace_id === auth.personal_workspace_id}
          serverRuntimes={serverRuntimes}
          aiConversation={aiConversation}
          aiActivityContext={aiActivityContext}
          modeStatus={modeStatus}
          workspacePage={workspacePage}
        />
      </ConversationProjection>
    );
  }
  if (window.kind === "server_forum") {
    const forumAvailable =
      forumWorkspacePage?.kind === "server" &&
      forumWorkspacePage.workspace_id === window.contextRef &&
      forumWorkspacePage.fixed_modules.some(
        (module) =>
          module.module_id === "server.forum" &&
          module.kind === "forum" &&
          module.availability === "available" &&
          module.service_mode === "workspace_service",
      );
    return forumAvailable &&
      auth.person_id !== null &&
      auth.person_id !== undefined ? (
      <RemoteForumView
        personId={auth.person_id}
        workspaceId={window.contextRef}
        presentation="window"
        onProjectionRefresh={onRefreshForumProjection}
        capabilityRuntime={forumCapabilityRuntime}
        {...(forumOwnerRuntime === undefined
          ? {}
          : { ownerRuntime: forumOwnerRuntime })}
        ownerControlsEnabled={forumOwnerControlsEnabled}
      />
    ) : (
      <div className="workspace-window-summary" role="status">
        <h2>论坛不可用</h2>
        <p>当前工作区未开放论坛，或服务器权限已经更新。</p>
      </div>
    );
  }
  if (window.kind === "fixed_module") {
    const definition = fixedModuleWindowDefinition(window.contextRef);
    if (definition?.rendererId === "notebook" && isNotebookModuleProjection(window.moduleInstance) &&
      workspacePage?.kind === "local_personal" &&
      modeStatus.capability_policy.personal_workspace && auth.person_id != null &&
      workspacePage.fixed_modules.some(module => module.module_id === "system.notebook" && module.kind === "notebook" && module.availability === "available")) {
      return <NotebookWindowSurface moduleInstance={window.moduleInstance}
        presentation={componentPresentationHost.hostKind === "full_page" ? "full" : window.moduleInstance.presentation}
        projection={componentPresentationHost.hostKind === "full_page" ? "full_page" : "window"}
        {...(onModuleBindingChange === undefined ? {} : { onBindingChange: onModuleBindingChange })}
        {...(onModuleTitleChange === undefined ? {} : { onTitleChange: onModuleTitleChange })} />;
    }
    if (definition?.rendererId === "multimedia" && isMultimediaModuleProjection(window.moduleInstance) &&
      workspacePage?.kind === "local_personal" && modeStatus.capability_policy.personal_workspace && auth.person_id != null &&
      workspacePage.fixed_modules.some(module => module.module_id === "system.multimedia" && module.kind === "multimedia" && module.availability === "available")) {
      return <MultimediaWindowSurface moduleInstance={window.moduleInstance}
        presentation={componentPresentationHost.hostKind === "full_page" ? "page" : window.moduleInstance.presentation}
        onPresentationChange={async presentation => {
          if (componentPresentationHost.hostKind === "full_page") await componentPresentationHost.setAppContentFullscreen(false);
          await onModulePresentationChange?.(presentation);
        }} {...(onModuleTitleChange === undefined ? {} : { onTitleChange: onModuleTitleChange })} />;
    }
    if (definition?.rendererId === "local_files" && workspacePage !== null && workspacePage !== undefined) {
      return <LocalFilesView workspace={workspacePage} personId={auth.person_id ?? null}
        windowSession={localFilesSessions?.session(window.id)} windowSessions={localFilesSessions}
        onExpand={componentPresentationHost.hostKind === "window" ? () => { void componentPresentationHost.setAppContentFullscreen(true); } : undefined}
        runtimeScope={serverRuntimes.runtimeScope} displayClosed={windowPresentation(window) === "closed"}
        onOpenTransfers={onOpenTransfers} onOpenLocalFileMedia={onOpenLocalFileMedia} />;
    }
    if (
      definition?.rendererId !== "pixel_room" ||
      auth.person_id === null ||
      auth.person_id === undefined ||
      workspacePage === null ||
      workspacePage === undefined ||
      aiConversation === null
    ) {
      return (
        <div
          className="workspace-window-summary"
          data-fixed-module-unavailable={window.contextRef}
          role="status"
        >
          <h2>模组不可用</h2>
          <p>当前窗口引用的模组未注册，或运行所需的身份与工作区尚未就绪。</p>
        </div>
      );
    }
    return (
      <PixelRoomWorkspaceSurface
        viewId={window.id}
        active={active}
        aiState={aiConversation.state}
        personalBeichenEnabled={modeStatus.capability_policy.personal_beichen}
        personId={auth.person_id}
        serverRuntimes={serverRuntimes}
        userDisplayName={auth.display_name?.trim() || "用户"}
        workspacePage={workspacePage}
        presentationPorts={roomPresentation}
      />
    );
  }
  return (
    <BrowserWindowView
      browserInstanceId={window.contextRef}
      initialUrl={window.browserUrl}
      windowOpacityPercent={browserOpacityPercent}
      onRequestFocus={onBrowserFocus}
      onSnapshotChange={(snapshot) => {
        const instance = snapshot.instances.find(
          (candidate) => candidate.browser_instance_id === window.contextRef,
        );
        if (instance !== undefined) {
          onBrowserSnapshotChange?.(instance.current_url, instance.title);
        }
      }}
    />
  );
}

export function windowSupportsFullPage(window: DesktopWindowRecord): boolean {
  if (window.kind !== "fixed_module") return true;
  return fixedModuleInstanceProjectionSupported(window.contextRef, window.moduleInstance) &&
    fixedModuleWindowDefinition(window.contextRef)?.instanceProjection?.fullPage === true;
}

function modulePresentationAvailability(window: DesktopWindowRecord, presentation: ModuleInstancePresentation): Readonly<{ available: boolean; reason?: string }> {
  if (window.kind !== "fixed_module" || window.moduleInstance === undefined ||
    !fixedModuleInstanceProjectionSupported(window.contextRef, { ...window.moduleInstance, presentation })) return { available: false };
  if (window.contextRef === "system.multimedia") return { available: true };
  if (presentation !== "read" && presentation !== "quick" && presentation !== "full") return { available: false };
  try { return getNotebookController(window.moduleInstance.instanceId).canPresent(presentation); }
  catch { return { available: false, reason: "文档会话尚未就绪。" }; }
}

function NotebookWindowSurface({ moduleInstance, presentation, projection, onTitleChange, onBindingChange }: Readonly<{
  moduleInstance: NotebookModuleInstanceProjection;
  presentation: NotebookInstancePresentation;
  projection: "window" | "full_page";
  onTitleChange?: (title: string) => void;
  onBindingChange?: (binding: ModuleInstanceBinding) => void;
}>) {
  const scopeVersion = useSyncExternalStore(subscribeNotebookRuntimeScope, getNotebookRuntimeScopeVersion, getNotebookRuntimeScopeVersion);
  const key = `${scopeVersion}:${moduleInstance.instanceId}`;
  const bindingId = moduleInstance.binding.kind === "document" ? moduleInstance.binding.documentId
    : moduleInstance.binding.kind === "source" ? moduleInstance.binding.sourceId : null;
  const [result, setResult] = useState<({ key: string; status: "ready" } | { key: string; status: "unavailable"; message: string }) | null>(null);
  const latestBinding = useRef(moduleInstance.binding);
  const bindingListener = useRef(onBindingChange);
  latestBinding.current = moduleInstance.binding;
  bindingListener.current = onBindingChange;
  useLayoutEffect(() => {
    let active = true;
    let unsubscribe: (() => void) | undefined;
    let stopFollowing: (() => void) | undefined;
    let lastBinding: ModuleInstanceBinding | null = null;
    const isCurrent = () => active && scopeVersion === getNotebookRuntimeScopeVersion();
    const publishReady = (controller: ReturnType<typeof getNotebookController>) => {
      if (!isCurrent() || controller.getSnapshot().retired) return;
      stopFollowing?.();
      stopFollowing = undefined;
      const publishBinding = () => {
        const snapshot = controller.getSnapshot();
        if (!isCurrent() || snapshot.retired) return;
        const binding: ModuleInstanceBinding = snapshot.currentBinding;
        if (lastBinding !== null && sameModuleInstanceBinding(lastBinding, binding)) return;
        lastBinding = binding;
        bindingListener.current?.(binding);
      };
      unsubscribe = controller.subscribe(publishBinding);
      publishBinding();
      setResult({ key, status: "ready" });
    };
    const publishFailure = (error: unknown) => {
      if (!isCurrent()) return;
      setResult({ key, status: "unavailable", message: notebookOpenFailureMessage(error) });
      if (!canRetryNotebookOpen(error)) {
        stopFollowing?.();
        stopFollowing = undefined;
      } else if (!stopFollowing) {
        stopFollowing = subscribeNotebookInstanceReopen({ instanceId: moduleInstance.instanceId, binding: latestBinding.current },
          { ready: publishReady, failed: publishFailure });
      }
    };
    void restoreNotebookInstance({ instanceId: moduleInstance.instanceId, binding: latestBinding.current })
      .then(publishReady, publishFailure);
    return () => { active = false; unsubscribe?.(); stopFollowing?.(); };
  }, [moduleInstance.instanceId, moduleInstance.binding.kind, bindingId, key, scopeVersion]);
  const currentResult = result?.key === key ? result : null;
  if (currentResult?.status !== "ready") return <div role="status" data-notebook-projection-state={currentResult?.status ?? "loading"}>
    {currentResult?.status === "unavailable" ? currentResult.message : "正在打开笔记本"}
  </div>;
  return <Suspense fallback={<div role="status">正在载入笔记本</div>}><NotebookView instanceId={moduleInstance.instanceId} presentation={presentation} projection={projection}
    {...(onTitleChange === undefined ? {} : { onTitleChange })} /></Suspense>;
}

function MultimediaWindowSurface({ moduleInstance, presentation, onPresentationChange, onTitleChange }: Readonly<{
  moduleInstance: MultimediaModuleInstanceProjection;
  presentation: MultimediaInstancePresentation;
  onPresentationChange: (presentation: MultimediaInstancePresentation) => void | Promise<void>;
  onTitleChange?: (title: string) => void;
}>) {
  const scopeVersion = useSyncExternalStore(subscribeMultimediaRuntimeScope, getMultimediaRuntimeScopeVersion, getMultimediaRuntimeScopeVersion);
  const key = `${scopeVersion}:${moduleInstance.instanceId}`;
  const [result, setResult] = useState<{ key: string; runtime: MultimediaRuntime | null; catalog: MultimediaResourceCatalog | null } | null>(null);
  const titleListener = useRef(onTitleChange);
  titleListener.current = onTitleChange;
  useEffect(() => {
    let active = true;
    let unsubscribe: (() => void) | undefined;
    let lastTitle = "";
    void restoreDesktopMultimediaInstance(moduleInstance.instanceId).then(runtime => {
      if (!active) return;
      const publishTitle = () => {
        const instance = runtime.module.snapshot().instances.find(item => item.id === moduleInstance.instanceId);
        const title = instance?.current?.title || "多媒体";
        if (title !== lastTitle) { lastTitle = title; titleListener.current?.(title); }
      };
      unsubscribe = runtime.module.subscribe(publishTitle);
      publishTitle();
      setResult({ key, runtime, catalog: getDesktopMultimediaResourceCatalog() });
    }).catch(() => { if (active) setResult({ key, runtime: null, catalog: null }); });
    return () => { active = false; unsubscribe?.(); };
  }, [key, moduleInstance.instanceId]);
  if (result?.key !== key) return <div role="status">正在打开多媒体</div>;
  if (!result.runtime || !result.catalog) return <div role="status">多媒体实例不可用，请检查本机身份和歌单存储。</div>;
  return <MultimediaCatalogSurface runtime={result.runtime} catalog={result.catalog} scopeVersion={scopeVersion}
    instanceId={moduleInstance.instanceId} presentation={presentation} onPresentationChange={onPresentationChange} />;
}

function MultimediaCatalogSurface({ runtime, catalog, scopeVersion, instanceId, presentation, onPresentationChange }: Readonly<{
  runtime: MultimediaRuntime;
  catalog: MultimediaResourceCatalog;
  scopeVersion: number;
  instanceId: string;
  presentation: MultimediaInstancePresentation;
  onPresentationChange: (presentation: MultimediaInstancePresentation) => void | Promise<void>;
}>) {
  const snapshot = useSyncExternalStore(catalog.subscribe, catalog.getSnapshot, catalog.getSnapshot);
  return <Suspense fallback={<div role="status">正在载入多媒体</div>}><MultimediaSurface
    runtime={runtime} instanceId={instanceId} displayMode={presentation} showModuleRail={false} catalog={snapshot}
    onUseResource={async (ref, selectedInstanceId) => {
      if (scopeVersion !== getMultimediaRuntimeScopeVersion() || selectedInstanceId !== instanceId) throw new Error("multimedia.owner_changed");
      const result = await createResourceUseCoordinator(undefined).use(mediaResourceTarget(ref), {
        instancePolicy: "existing", requestedInstanceId: instanceId, expectedModuleId: "system.multimedia",
      });
      if (scopeVersion !== getMultimediaRuntimeScopeVersion()) throw new Error("multimedia.owner_changed");
      if (result.status !== "opened" || result.route !== "module" || result.moduleInstanceId !== instanceId) throw new Error("resource.use_module_open_unconfirmed");
    }}
    onDisplayModeChange={onPresentationChange} /></Suspense>;
}

function ComponentViewHost({
  window,
  workspaceId,
  sourcePersonId,
  localPersonalView,
  presentationHost,
  onActivitySelectionChange,
  localFileMediaSeed,
  onLocalFileMediaSeedConsumed,
}: Readonly<{
  window: Extract<DesktopWindowRecord, { kind: "component_view" }>;
  workspaceId: string | null;
  sourcePersonId: string | null;
  localPersonalView: boolean;
  presentationHost: ComponentAppPresentationHost;
  onActivitySelectionChange: (selection: ActivityObjectRef | null) => void;
  localFileMediaSeed?: LocalFileMediaSeed | null | undefined;
  onLocalFileMediaSeedConsumed?: ((seed: LocalFileMediaSeed) => void) | undefined;
}>) {
  const presentationTarget = useRef<HTMLDivElement>(null);
  const presentation = useMemo(
    () =>
      createComponentPresentationPort(
        presentationHost,
        () => presentationTarget.current,
      ),
    [presentationHost],
  );
  const target = window.renderTarget;
  if (target.kind === "declarative" && target.schema_id === "yichen.blank" && localPersonalView) {
    return <BlankComponentSurface key={JSON.stringify([sourcePersonId, workspaceId, window.componentId, window.bindingId, window.bindingRevision])}
      componentId={window.componentId} bindingId={window.bindingId} revision={window.bindingRevision} />;
  }
  if (target.kind === "trusted_local_bundle" && localPersonalView) {
    return <ComponentLocalBundleSurface bindingId={window.bindingId} bindingRevision={window.bindingRevision}
      componentId={window.componentId} instanceId={window.instanceId} />;
  }
  if (target.kind === "host_builtin") {
    const registration = resolveComponentRenderer(target.renderer_id);
    if (registration !== null) {
      const Renderer = registration.Renderer;
      const rendererId = registration.metadata.rendererId;
      const rendererLabel = registration.metadata.label;
      return (
        <div
          ref={presentationTarget}
          className="component-window-host"
          data-component-id={window.componentId}
          data-instance-id={window.instanceId}
          data-view-id={window.viewId}
          data-viewport-style-id={window.viewportStyleId}
          data-style-profile={window.styleProfileRef}
        >
          <ComponentRendererErrorBoundary
            key={rendererId}
            componentId={window.componentId}
            instanceId={window.instanceId}
            fallback={
              <ComponentRendererState
                kind="error"
                window={window}
                rendererRef={rendererId}
                label="组件视图不可用"
                detail={`${rendererLabel}加载失败，请刷新视窗后重试`}
              />
            }
          >
            <Suspense
              fallback={
                <ComponentRendererState
                  kind="loading"
                  window={window}
                  rendererRef={rendererId}
                  label="组件视图加载中"
                  detail={rendererLabel}
                />
              }
            >
              <Renderer
                instanceId={window.instanceId}
                presentation={presentation}
                viewportStyleId={window.viewportStyleId}
                businessObjectRef={window.businessObjectRef}
                workspaceId={workspaceId}
                sourcePersonId={sourcePersonId ?? undefined}
                onActivitySelectionChange={onActivitySelectionChange}
                localFileMediaSeed={localFileMediaSeed}
                onLocalFileMediaSeedConsumed={onLocalFileMediaSeedConsumed}
              />
            </Suspense>
          </ComponentRendererErrorBoundary>
        </div>
      );
    }
  }
  const rendererRef = target.kind === "host_builtin" ? target.renderer_id
    : target.kind === "declarative" ? target.schema_id : window.componentId;
  return (
    <ComponentRendererState
      kind="error"
      window={window}
      rendererRef={rendererRef}
      label="组件视图不可用"
      detail="当前渲染目标尚未注册"
    />
  );
}

const UNAVAILABLE_COMPONENT_PRESENTATION_HOST: ComponentAppPresentationHost =
  Object.freeze({
    hostKind: "window",
    appContentFullscreen: false,
    setAppContentFullscreen: async () => {},
  });

class ComponentRendererErrorBoundary extends Component<
  Readonly<{
    children: ReactNode;
    componentId: string;
    instanceId: string;
    fallback: ReactNode;
  }>,
  Readonly<{ failed: boolean }>
> {
  override state = { failed: false };

  static getDerivedStateFromError(): Readonly<{ failed: boolean }> {
    return { failed: true };
  }

  override componentDidCatch(error: Error): void {
    if (isComponentInstanceResourceCapacityError(error)) return;
    const loaderFailed = error instanceof ComponentRendererLoadError;
    void recordYichenDiagnostic({
      code: loaderFailed
        ? "component.renderer_load_failed"
        : "component.render_failed",
      componentId: this.props.componentId,
      instanceId: this.props.instanceId,
      causeCode: loaderFailed
        ? "component.renderer_module_load_failed"
        : "component.renderer_execution_failed",
    });
  }

  override render() {
    if (this.state.failed) return this.props.fallback;
    return this.props.children;
  }
}

function ComponentRendererState({
  kind,
  window,
  rendererRef,
  label,
  detail,
}: Readonly<{
  kind: "error" | "loading";
  window: Extract<DesktopWindowRecord, { kind: "component_view" }>;
  rendererRef: string;
  label: string;
  detail: string;
}>) {
  return (
    <div
      className="component-window-host component-renderer-state"
      role={kind === "error" ? "alert" : "status"}
      aria-busy={kind === "loading"}
      data-state={kind}
      data-component-id={window.componentId}
      data-instance-id={window.instanceId}
      data-view-id={window.viewId}
      data-render-kind={window.renderTarget.kind}
      data-renderer-ref={rendererRef}
    >
      <div className="component-renderer-state__body">
        <strong>{label}</strong>
        <span>{detail}</span>
        {kind === "error" ? <code>{rendererRef}</code> : null}
      </div>
    </div>
  );
}

function WorkspaceSummary({
  auth,
  modeStatus,
  window,
}: Readonly<{
  auth: IdentityAuthStatus;
  modeStatus: RuntimeModeStatus;
  window: DesktopWindowRecord;
}>) {
  return (
    <div className="workspace-window-summary">
      <h2>本机个人工作区</h2>
      <dl>
        <dt>工作区</dt>
        <dd>{shortId(window.contextRef)}</dd>
        <dt>当前身份</dt>
        <dd>{auth.display_name}</dd>
        <dt>运行模式</dt>
        <dd>{modeStatus.mode}</dd>
      </dl>
    </div>
  );
}

function shortId(value: string): string {
  return `${value.slice(0, 8)}…${value.slice(-4)}`;
}
