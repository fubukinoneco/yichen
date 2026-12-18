import { useEffect, useEffectEvent, useLayoutEffect, useRef, useState } from "react";

import { publishNotification } from "../notifications/notification-center.js";
import {
  desktopWindowRuntime,
  type LogicalWindowResize,
  type LogicalWindowSize,
} from "../platform/desktop-window-runtime.js";
import { workbenchPresentationStorage } from "../platform/workbench-presentation-storage.js";
import {
  DEFAULT_DESKTOP_HOST_SIZE,
  normalizeHostWindowSize,
  type WindowAction,
  type WindowManagerState,
  type WindowViewport,
} from "../windows/window-state.js";

const LAYOUT_RESTORE_MIN_SETTLE_MS = 160;
const LAYOUT_RESTORE_FALLBACK_SETTLE_MS = 800;
const LAYOUT_RESTORE_TIMEOUT_MS = 5_000;
const LAYOUT_RESTORE_STABLE_SAMPLES = 4;
const WORKBENCH_RESIZE_SAVE_DELAY_MS = 2_000;

type HostApplication = Readonly<{
  key: string;
  viewport: WindowViewport | null;
  observeViewport: boolean;
}>;

function sizesMatch(left: WindowViewport, right: WindowViewport): boolean {
  return Math.abs(left.width - right.width) <= 2 && Math.abs(left.height - right.height) <= 2;
}

async function waitForStableLayoutViewport(
  expectedHostSize: WindowViewport,
  read: () => Promise<Readonly<{ host: WindowViewport; viewport: WindowViewport }> | null>,
  isCurrent: () => boolean,
): Promise<WindowViewport | null> {
  const startedAt = performance.now();
  let previousSignature = "";
  let stableSamples = 0;
  let lastStableViewport: WindowViewport | null = null;
  while (performance.now() - startedAt < LAYOUT_RESTORE_TIMEOUT_MS) {
    await new Promise<void>((resolve) => window.requestAnimationFrame(() => resolve()));
    if (!isCurrent()) return null;
    const result = await read();
    if (!isCurrent()) return null;
    if (result === null) {
      previousSignature = "";
      stableSamples = 0;
      continue;
    }
    const { host, viewport } = result;
    const signature = `${Math.round(host.width)}:${Math.round(host.height)}:${viewport.width}:${viewport.height}`;
    if (signature === previousSignature) stableSamples += 1;
    else {
      previousSignature = signature;
      stableSamples = 1;
    }
    const elapsed = performance.now() - startedAt;
    if (stableSamples >= LAYOUT_RESTORE_STABLE_SAMPLES) {
      lastStableViewport = viewport;
      if (elapsed >= LAYOUT_RESTORE_MIN_SETTLE_MS &&
          (sizesMatch(host, expectedHostSize) || elapsed >= LAYOUT_RESTORE_FALLBACK_SETTLE_MS)) return viewport;
    }
  }
  if (lastStableViewport !== null) return lastStableViewport;
  return null;
}

function measureDesktopViewport(): WindowViewport | null {
  const layer = document.querySelector<HTMLElement>(".window-layer");
  if (layer === null || layer.clientWidth < 240 || layer.clientHeight < 160) return null;
  return { width: layer.clientWidth, height: layer.clientHeight };
}

export function createWorkbenchResizeSave(
  initial: LogicalWindowSize | null,
  read: () => Promise<LogicalWindowSize | null>,
  save: (size: WindowViewport) => void,
  isCurrent: () => boolean,
) {
  let baseline = initial;
  let timer: ReturnType<typeof setTimeout> | null = null;
  let sequence = 0;
  const cancel = () => {
    sequence += 1;
    if (timer !== null) clearTimeout(timer);
    timer = null;
  };
  return {
    cancel,
    observe(event: LogicalWindowResize): void {
      cancel();
      if (!isCurrent()) return;
      if (event.source === "scale" || (baseline !== null && event.scaleFactor !== baseline.scaleFactor)) {
        baseline = event;
        return;
      }
      if (baseline !== null && sizesMatch(baseline.size, event.size)) return;
      const observed = sequence;
      timer = setTimeout(() => {
        timer = null;
        void read().then((current) => {
          if (!isCurrent() || observed !== sequence || current === null ||
              current.scaleFactor !== event.scaleFactor || !sizesMatch(current.size, event.size)) return;
          baseline = current;
          save(normalizeHostWindowSize(current.size));
        }).catch(() => undefined);
      }, WORKBENCH_RESIZE_SAVE_DELAY_MS);
    },
  };
}

export function useDesktopHostGeometry({ manager, dispatch, workbench, desktopViewportAvailable, workspaceId,
  personId, workbenchOwnerId, workbenchSaveEnabled }: Readonly<{
  manager: WindowManagerState;
  dispatch: (action: WindowAction) => void;
  workbench: boolean;
  desktopViewportAvailable: boolean;
  workspaceId: string;
  personId: string | null;
  workbenchOwnerId: string | null;
  workbenchSaveEnabled: boolean;
}>): boolean {
  const [application, setApplication] = useState<HostApplication | null>(null);
  const { activeDesktopId, hostRestorePending, hostWindowSize, layoutEpoch, layoutRevision, uiScale } = manager;
  const nativeDesktopId = manager.perDesktopHostWindow ? activeDesktopId : null;
  const editing = !workbench && manager.layoutMode === "editing";
  const ownWorkbench = workbench && workbenchOwnerId !== null;
  const surfaceKey = JSON.stringify([personId, workspaceId, layoutEpoch, ownWorkbench, ownWorkbench ? null : nativeDesktopId]);
  const desired = !ownWorkbench && !editing ? hostWindowSize : null;
  const width = desired?.width;
  const height = desired?.height;
  const applicationKey = JSON.stringify([surfaceKey, editing, uiScale, width, height, desktopViewportAvailable]);
  const lastRequestedSurface = useRef<string | null>(null);
  const restoreEditingSurface = useRef(false);
  const editingRevision = useRef<number | null>(null);
  const readDesktopState = useEffectEvent(() => ({ hostWindowSize, layoutRevision, hostRestorePending }));
  const desktopScope = useEffectEvent(() => ({ desktopId: activeDesktopId, layoutEpoch }));
  const canSaveWorkbench = useEffectEvent(() => workbenchSaveEnabled);
  // Resize input is suspended at commit, before a previous listener or timer can write across surfaces.
  useLayoutEffect(() => {
    let current = true;
    let stop: (() => void) | undefined;
    let autosave: ReturnType<typeof createWorkbenchResizeSave> | undefined;
    const isCurrent = () => current;
    setApplication(null);
    if (lastRequestedSurface.current !== surfaceKey) {
      lastRequestedSurface.current = surfaceKey;
      restoreEditingSurface.current = editing;
      editingRevision.current = null;
    }
    const desktop = readDesktopState();
    if (editing) editingRevision.current = desktop.layoutRevision;
    // Only a committed edit advances the revision. Cancel and surface changes
    // must still restore their normal bounds, even from a maximized window.
    const committedHere = !workbench && !editing && !desktop.hostRestorePending &&
      editingRevision.current !== null && desktop.layoutRevision > editingRevision.current;
    if (!editing && !committedHere) editingRevision.current = null;

    void (async () => {
      try {
        const keepMaximized = committedHere && await desktopWindowRuntime.isMaximized();
        if (!current) return;
        const restoreSize = workbench && workbenchOwnerId !== null
          ? workbenchPresentationStorage.load(workbenchOwnerId).hostWindow ?? DEFAULT_DESKTOP_HOST_SIZE
          : width !== undefined && height !== undefined && !keepMaximized ? { width, height }
            : editing && restoreEditingSurface.current ? desktop.hostWindowSize : null;
        let settledViewport: WindowViewport | null = null;
        const awaitSettledHost = async () => {
          if (restoreSize === null) return null;
          return waitForStableLayoutViewport(restoreSize, async () => {
            const host = await desktopWindowRuntime.logicalSize();
            return host === null || host.width <= 0 || host.height <= 0 ? null : { host, viewport: host };
          }, isCurrent);
        };
        const applied = await desktopWindowRuntime.applyLayout({
          surfaceKey, resizable: ownWorkbench || editing, uiScale, restoreSize,
        }, isCurrent);
        if (!current || !applied) return;
        if (workbench && workbenchOwnerId !== null && restoreSize !== null) {
          const settledHost = await awaitSettledHost();
          if (!current) return;
          const initial = settledHost === null ? null : await desktopWindowRuntime.normalLogicalSize();
          if (!current) return;
          autosave = createWorkbenchResizeSave(initial, () => desktopWindowRuntime.normalLogicalSize(), (size) => {
            if (!workbenchPresentationStorage.save(workbenchOwnerId, { hostWindow: size })) {
              publishNotification({ source: "对话工作台", message: "窗口尺寸未能保存", level: "warning" });
            }
          }, () => current && canSaveWorkbench());
        } else if (!workbench && desktopViewportAvailable && restoreSize !== null) {
          settledViewport = await waitForStableLayoutViewport(restoreSize, async () => {
            const viewport = measureDesktopViewport();
            const host = await desktopWindowRuntime.logicalSize();
            return viewport === null || host === null ? null : { host, viewport };
          }, isCurrent);
        }
        if (!current) return;
        restoreEditingSurface.current = false;
        setApplication({ key: applicationKey, viewport: settledViewport,
          observeViewport: restoreSize === null || settledViewport !== null });
        if (!editing && autosave === undefined) return;
        let resizeSequence = 0;
        const onResize = (event: LogicalWindowResize) => {
          if (!current) return;
          autosave?.observe(event);
          if (!editing) return;
          const sequence = ++resizeSequence;
          if (event.source !== "resize") return;
          void desktopWindowRuntime.normalLogicalSize().then((size) => {
            if (current && sequence === resizeSequence && size !== null && size.scaleFactor === event.scaleFactor &&
                sizesMatch(size.size, event.size)) dispatch({
              type: "window.host_resized", size: size.size, scope: desktopScope(),
            });
          }).catch(() => undefined);
        };
        const unlisten = await desktopWindowRuntime.listenLogicalResize(onResize);
        if (current) stop = unlisten;
        else unlisten();
      } catch {
        if (!current) return;
        setApplication({ key: applicationKey, viewport: null, observeViewport: false });
        publishNotification({ source: "桌面布局", message: "宿主窗口布局参数未能应用", level: "warning" });
      }
    })();
    return () => {
      current = false;
      autosave?.cancel();
      stop?.();
    };
  }, [applicationKey, surfaceKey, workbench, ownWorkbench, editing, uiScale, width, height,
    desktopViewportAvailable, workbenchOwnerId, dispatch]);

  useEffect(() => {
    if (application?.key !== applicationKey || workbench || !hostRestorePending) return;
    const { viewport } = application;
    const identity = { revision: layoutRevision, layoutEpoch, desktopId: activeDesktopId };
    if (viewport === null) dispatch({ type: "layout.host_restore_aborted", ...identity });
    else dispatch({ type: "layout.host_restore_completed", ...identity, viewport });
  }, [application, applicationKey, workbench, hostRestorePending, layoutRevision, layoutEpoch, activeDesktopId, dispatch]);

  return !workbench && application?.key === applicationKey && application.observeViewport && !hostRestorePending;
}
