import { CornerDownLeft, FileCode2, Focus, Globe2, LoaderCircle } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";

import type {
  BrowserInstanceSnapshot,
  BrowserRuntimeSnapshot,
  BrowserSurfaceBounds,
  BrowserSurfaceRegion,
} from "../../../../../.tmp/yichen-contracts/index.js";
import { DesktopRuntimeError } from "../../core/desktop-runtime-error.js";
import { effectAttributes } from "../../design/effects.js";
import { publishNotification } from "../../notifications/notification-center.js";
import {
  browserRuntime,
  hasNativeBrowserRuntime,
  normalizeBrowserAddress,
  type BrowserSurfaceRuntime,
} from "../../platform/browser-runtime.js";

let nextSurfaceSession = 0;

export function BrowserWindowView({
  browserInstanceId,
  initialUrl,
  windowOpacityPercent = 100,
  onRequestFocus,
  onSnapshotChange,
  document: localDocument,
  addressLocked = false,
  runtime = browserRuntime,
}: Readonly<{
  browserInstanceId: string;
  initialUrl: string | null;
  windowOpacityPercent?: number | undefined;
  onRequestFocus?: (() => void) | undefined;
  onSnapshotChange?: ((snapshot: BrowserRuntimeSnapshot) => void) | undefined;
  document?: Readonly<{ title: string; focus: () => Promise<void> }>;
  addressLocked?: boolean;
  runtime?: BrowserSurfaceRuntime | undefined;
}>) {
  const nativeRuntime = hasNativeBrowserRuntime();
  const surfaceRef = useRef<HTMLDivElement>(null);
  const inputFocusedRef = useRef(false);
  const onSnapshotChangeRef = useRef(onSnapshotChange);
  const onRequestFocusRef = useRef(onRequestFocus);
  const lastReportedProjectionRef = useRef<BrowserWindowProjection | null>(
    null,
  );
  const restoreInitialUrlRef = useRef({ browserInstanceId, initialUrl });
  const surfaceSessionRef = useRef({
    browserInstanceId,
    id: createSurfaceSessionId(),
  });
  if (surfaceSessionRef.current.browserInstanceId !== browserInstanceId) {
    surfaceSessionRef.current = {
      browserInstanceId,
      id: createSurfaceSessionId(),
    };
    restoreInitialUrlRef.current = { browserInstanceId, initialUrl };
  }
  const surfaceSessionId = surfaceSessionRef.current.id;
  const [instance, setInstance] = useState<BrowserInstanceSnapshot | null>(
    null,
  );
  const [draftUrl, setDraftUrl] = useState(initialUrl ?? "");
  const [instanceReady, setInstanceReady] = useState(false);
  const [surfaceAttached, setSurfaceAttached] = useState(false);
  const [surfaceVisible, setSurfaceVisible] = useState(false);
  const [busyAction, setBusyAction] = useState<"navigate" | null>(null);
  const [message, setMessage] = useState<string | null>(null);
  const reportFailure = useCallback((message: string) => {
    setMessage(message);
    publishNotification({ source: "浏览器", message, level: "error" });
  }, []);

  useEffect(() => {
    onSnapshotChangeRef.current = onSnapshotChange;
    onRequestFocusRef.current = onRequestFocus;
  }, [onRequestFocus, onSnapshotChange]);

  useEffect(() => {
    let activeSubscription = true;
    let unsubscribe: (() => void) | null = null;
    void runtime
      .subscribeSurfaceFocus((focusedInstanceId) => {
        if (activeSubscription && focusedInstanceId === browserInstanceId) {
          onRequestFocusRef.current?.();
        }
      })
      .then((stop) => {
        if (activeSubscription) unsubscribe = stop;
        else stop();
      })
      .catch(() => undefined);
    return () => {
      activeSubscription = false;
      unsubscribe?.();
    };
  }, [browserInstanceId, runtime]);

  useEffect(() => {
    let mounted = true;
    let unsubscribe: (() => void) | null = null;
    let established = false;

    const acceptSnapshot = (snapshot: BrowserRuntimeSnapshot) => {
      if (!mounted) return;
      const next = snapshot.instances.find(
        (candidate) => candidate.browser_instance_id === browserInstanceId,
      );
      setInstance(next ?? null);
      setInstanceReady(next !== undefined);
      if (
        next?.current_url !== undefined &&
        next.current_url !== null &&
        !inputFocusedRef.current
      ) {
        setDraftUrl(next.current_url);
      }
      reportProjectionChange(snapshot, next);
    };

    const reportProjectionChange = (
      snapshot: BrowserRuntimeSnapshot,
      next: BrowserInstanceSnapshot | undefined,
    ) => {
      if (next === undefined) return;
      const projection = {
        browserInstanceId: next.browser_instance_id,
        currentUrl: next.current_url,
        title: next.title,
      };
      if (
        !browserWindowProjectionChanged(
          lastReportedProjectionRef.current,
          projection,
        )
      ) {
        return;
      }
      lastReportedProjectionRef.current = projection;
      onSnapshotChangeRef.current?.(snapshot);
    };

    void (async () => {
      try {
        let snapshot = await runtime.snapshot();
        let current = snapshot.instances.find(
          (candidate) => candidate.browser_instance_id === browserInstanceId,
        );
        if (current === undefined && runtime.restore !== undefined) {
          snapshot = await runtime.restore(
            browserInstanceId,
            restoreInitialUrlRef.current.initialUrl,
          );
          current = snapshot.instances.find(
            (candidate) => candidate.browser_instance_id === browserInstanceId,
          );
        }
        if (!mounted) return;
        established = current !== undefined;
        acceptSnapshot(snapshot);
        unsubscribe = await runtime.subscribe(acceptSnapshot);
        if (!mounted) unsubscribe();
      } catch {
        if (mounted) {
          reportFailure(localDocument === undefined ? "浏览器实例无法恢复，请关闭窗口后重新创建" : "本地 HTML 预览不可用");
          setInstanceReady(false);
        }
      }
    })();

    return () => {
      mounted = false;
      unsubscribe?.();
      if (nativeRuntime && established) {
        void runtime
          .releaseSurface(browserInstanceId, surfaceSessionId)
          .catch(() => undefined);
      }
    };
  }, [browserInstanceId, localDocument?.title, nativeRuntime, reportFailure, runtime, surfaceSessionId]);

  useEffect(() => {
    if (!nativeRuntime || !instanceReady) return;
    let stopped = false;
    let frame: number | null = null;
    let syncing = false;
    let pending: Readonly<{
      bounds: BrowserSurfaceBounds;
      visible: boolean;
      visibleRegions: ReadonlyArray<BrowserSurfaceRegion>;
    }> | null = null;
    let lastSignature = "";

    const flush = async () => {
      if (syncing) return;
      syncing = true;
      try {
        while (pending !== null && !stopped) {
          const request = pending;
          pending = null;
          try {
            const result = await runtime.syncSurface(
              browserInstanceId,
              surfaceSessionId,
              request.bounds,
              windowOpacityPercent,
              request.visible,
              request.visibleRegions,
            );
            if (!stopped) {
              setSurfaceAttached(result.attached);
              setSurfaceVisible(result.visible);
              setMessage(null);
            }
          } catch (cause) {
            // Region sync is fail-closed: a malformed/stale region must never
            // leave an earlier native surface above the DOM compositor.
            if (!stopped) void runtime
              .syncSurface(
                browserInstanceId,
                surfaceSessionId,
                request.bounds,
                windowOpacityPercent,
                false,
                [],
              )
              .catch(() => undefined);
            if (!stopped) {
              setSurfaceVisible(false);
              reportFailure(browserSurfaceFailureMessage(cause));
            }
          }
        }
      } finally {
        syncing = false;
        if (!stopped && pending !== null) void flush();
      }
    };

    const syncFromDom = () => {
      const surface = surfaceRef.current;
      if (surface !== null) {
        const rect = surface.getBoundingClientRect();
        const uiScale = desktopUiScale(surface);
        const bounds = logicalBounds(rect, uiScale);
        const documentVisible = document.visibilityState === "visible";
        const visible = documentVisible && rect.width >= 1 && rect.height >= 1;
        const visibleRegions =
          visible && !desktopSurfaceFullyOccluded(surface)
            ? logicalVisibleRegions(
                rect,
                browserSurfaceOccluders(surface),
                uiScale,
              )
            : [];
        const regionSignature = visibleRegions
          .map(
            (region) =>
              `${region.x}:${region.y}:${region.width}:${region.height}`,
          )
          .join(";");
        const signature = `${bounds.x}:${bounds.y}:${bounds.width}:${bounds.height}:${windowOpacityPercent}:${visible}:${regionSignature}`;
        if (signature !== lastSignature) {
          lastSignature = signature;
          pending = { bounds, visible, visibleRegions };
          void flush();
        }
      }
    };

    const scheduleSync = () => {
      if (stopped || frame !== null) return;
      frame = window.requestAnimationFrame(() => {
        frame = null;
        syncFromDom();
      });
    };

    const surface = surfaceRef.current;
    const desktop = surface?.closest<HTMLElement>(".desktop-system") ?? null;
    const layer = surface?.closest<HTMLElement>(".window-layer") ?? null;
    const desktopWindow =
      surface?.closest<HTMLElement>(".desktop-window") ?? null;
    const aiPanel = document.querySelector<HTMLElement>(
      ".conversation-floating-layer > .conversation-floating-panel",
    );
    const notificationLayer = document.querySelector<HTMLElement>(
      ".notification-layer",
    );
    const resizeObserver = new ResizeObserver(scheduleSync);
    if (surface !== null) resizeObserver.observe(surface);
    if (layer !== null) resizeObserver.observe(layer);
    if (aiPanel !== null) resizeObserver.observe(aiPanel);
    if (notificationLayer !== null) resizeObserver.observe(notificationLayer);
    const mutationObserver = new MutationObserver(scheduleSync);
    if (desktop !== null) {
      mutationObserver.observe(desktop, {
        attributes: true,
        childList: true,
        subtree: true,
        attributeFilter: [
          "data-subpage-open",
          "data-native-surface-blocked",
          "data-workbench-native-surface-blocked",
          "data-workbench-overlay-open",
          "data-ui-scale",
          "data-window-id",
          "data-window-z",
          "open",
          "style",
        ],
      });
    }
    mutationObserver.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ["data-yichen-notification-visible"],
    });
    if (layer !== null) {
      mutationObserver.observe(layer, {
        attributes: true,
        attributeFilter: ["data-layout-mode"],
      });
    }
    if (desktopWindow !== null) {
      mutationObserver.observe(desktopWindow, {
        attributes: true,
        attributeFilter: ["style"],
      });
    }
    if (aiPanel !== null) {
      mutationObserver.observe(aiPanel, {
        attributes: true,
        attributeFilter: ["style"],
      });
    }
    if (notificationLayer !== null) {
      mutationObserver.observe(notificationLayer, {
        attributes: true,
        childList: true,
        subtree: true,
        attributeFilter: ["style"],
      });
    }
    document.addEventListener("visibilitychange", scheduleSync);
    if (runtime !== browserRuntime) document.addEventListener("scroll", scheduleSync, true);
    window.addEventListener("resize", scheduleSync);
    scheduleSync();

    return () => {
      stopped = true;
      pending = null;
      if (frame !== null) window.cancelAnimationFrame(frame);
      resizeObserver.disconnect();
      mutationObserver.disconnect();
      document.removeEventListener("visibilitychange", scheduleSync);
      if (runtime !== browserRuntime) document.removeEventListener("scroll", scheduleSync, true);
      window.removeEventListener("resize", scheduleSync);
    };
  }, [
    browserInstanceId,
    instanceReady,
    nativeRuntime,
    reportFailure,
    runtime,
    surfaceSessionId,
    windowOpacityPercent,
  ]);

  async function navigate() {
    if (addressLocked) return;
    let normalized: string;
    try {
      normalized = normalizeBrowserAddress(draftUrl);
    } catch {
      reportFailure("请输入有效的 HTTP 或 HTTPS 网址");
      return;
    }
    setBusyAction("navigate");
    setMessage(null);
    try {
      const snapshot = await runtime.navigate(
        browserInstanceId,
        normalized,
      );
      setDraftUrl(normalized);
      applySnapshot(snapshot);
    } catch {
      reportFailure("网页无法打开，请检查网址和网络连接");
    } finally {
      setBusyAction(null);
    }
  }

  function applySnapshot(snapshot: BrowserRuntimeSnapshot) {
    const next = snapshot.instances.find(
      (candidate) => candidate.browser_instance_id === browserInstanceId,
    );
    setInstance(next ?? null);
    setInstanceReady(next !== undefined);
    if (next !== undefined) {
      const projection = {
        browserInstanceId: next.browser_instance_id,
        currentUrl: next.current_url,
        title: next.title,
      };
      if (
        browserWindowProjectionChanged(
          lastReportedProjectionRef.current,
          projection,
        )
      ) {
        lastReportedProjectionRef.current = projection;
        onSnapshotChangeRef.current?.(snapshot);
      }
    }
  }

  return (
    <div
      className="browser-window-host browser-window-view"
      data-surface-visible={surfaceVisible}
      data-surface-attached={surfaceAttached}
    >
      {localDocument !== undefined ? <div className="browser-window-toolbar" aria-label="本地 HTML 预览">
        <FileCode2 size={16} aria-hidden="true" />
        <strong title={localDocument.title}>{localDocument.title}</strong>
        <button type="button" aria-label="聚焦文档" title="聚焦文档" disabled={!surfaceVisible}
          onClick={() => { void localDocument.focus().catch(() => reportFailure("本地 HTML 预览不可用")); }}>
          <Focus size={15} aria-hidden="true" />
        </button>
      </div> : addressLocked ? <div className="browser-window-toolbar" aria-label="保留的网页">
        <Globe2 size={16} aria-hidden="true" />
        <strong title={draftUrl}>{draftUrl}</strong>
      </div> : <form
        className="browser-window-toolbar"
        aria-label="浏览器地址栏"
        onSubmit={(event) => {
          event.preventDefault();
          void navigate();
        }}
      >
        <Globe2 size={16} aria-hidden="true" />
        <input
          type="text"
          inputMode="url"
          autoCapitalize="none"
          autoCorrect="off"
          spellCheck={false}
          aria-label="网页地址"
          placeholder="输入网址"
          value={draftUrl}
          onFocus={() => {
            inputFocusedRef.current = true;
          }}
          onBlur={() => {
            inputFocusedRef.current = false;
          }}
          onChange={(event) => setDraftUrl(event.target.value)}
        />
        <button
          type="submit"
          aria-label="跳转"
          title="跳转"
          data-tooltip="跳转"
          disabled={busyAction !== null || !instanceReady}
          {...effectAttributes("press_feedback")}
        >
          {busyAction === "navigate" ? (
            <LoaderCircle className="spin" size={15} aria-hidden="true" />
          ) : (
            <CornerDownLeft size={15} aria-hidden="true" />
          )}
        </button>
      </form>}

      <div className="browser-window-surface" ref={surfaceRef}>
        {surfaceVisible ? null : (
          <div className="browser-window-placeholder" role="status">
            {message === null ? (
              <>
                <Globe2 size={22} aria-hidden="true" />
                <span>
                  {nativeRuntime
                    ? localDocument === undefined ? surfaceStatus(instance) : "正在检查本地 HTML 预览"
                    : "网页视图仅在易辰桌面客户端中运行"}
                </span>
              </>
            ) : (
              <span role="alert">{message}</span>
            )}
          </div>
        )}
      </div>
    </div>
  );
}

export function browserSurfaceFailureMessage(cause: unknown): string {
  const code = cause instanceof DesktopRuntimeError ? cause.code : null;
  switch (code) {
    case "browser.document_intent_unavailable":
    case "browser.document_isolation_unavailable":
    case "browser.document_scope_denied":
      return "本地 HTML 预览不可用";
    case "browser.storage_path_unsafe":
    case "browser.storage_owner_invalid":
    case "browser.profile_override_rejected":
    case "browser.profile_binding_mismatch":
    case "browser.profile_loader_path_unsupported":
    case "webview2.runtime_link_rejected":
      return "浏览器资料目录未通过安全校验，网页未打开";
    case "browser.storage_unavailable":
    case "browser.storage_identity_unavailable":
    case "browser.profile_attestation_unavailable":
    case "browser.profile_attestation_timeout":
    case "webview2.profile_unavailable":
      return "无法读取本机浏览器资料，网页未打开";
    case "webview2.profile_version_unknown":
      return "无法确认浏览器资料的版本，网页未打开";
    case "webview2.profile_runtime_downgrade_rejected":
      return "浏览器资料需要较新的网页运行库，网页未打开";
    case "webview2.controller_unavailable":
    case "webview2.runtime_attestation_timeout":
    case "webview2.runtime_version_mismatch":
    case "webview2.runtime_location_mismatch":
    case "browser.surface_create_failed":
      return "本机网页运行库未能启动或未通过校验";
    case "browser.request_guard_install_failed":
    case "browser.request_guard_install_timeout":
    case "browser.request_guard_runtime_unsupported_or_failed":
    case "browser.request_guard_unsupported":
      return "网页安全防护未能启动，网页未打开";
    default:
      return "网页视图暂时不可用，请关闭窗口后重试";
  }
}

export type BrowserWindowProjection = Readonly<{
  browserInstanceId: string;
  currentUrl: string | null;
  title: string;
}>;

export function browserWindowProjectionChanged(
  previous: BrowserWindowProjection | null,
  current: BrowserWindowProjection,
): boolean {
  return (
    previous === null ||
    previous.browserInstanceId !== current.browserInstanceId ||
    previous.currentUrl !== current.currentUrl ||
    previous.title !== current.title
  );
}

function createSurfaceSessionId(): string {
  nextSurfaceSession += 1;
  return `browser-surface-session-${Date.now().toString(36)}-${nextSurfaceSession.toString(36)}`;
}

export type BrowserSurfaceRect = Readonly<{
  left: number;
  top: number;
  width: number;
  height: number;
}>;

export const EMBEDDED_NATIVE_PANEL_OVERLAY = 'dialog[open], [data-native-surface-overlay="true"], .system-context-menu[role="menu"]';

/** Shared native-child geometry; all regions come from the trusted desktop DOM. */
export function desktopNativeSurfaceLayout(surface: HTMLElement, embeddedPanel = false): Readonly<{
  bounds: BrowserSurfaceBounds;
  visible: boolean;
  visibleRegions: ReadonlyArray<BrowserSurfaceRegion>;
}> {
  const rect = surface.getBoundingClientRect();
  const scale = desktopUiScale(surface);
  const pane = embeddedPanel ? embeddedSurfaceViewport(surface, rect) : rect;
  const visible = document.visibilityState === "visible" && rect.width >= 1 && rect.height >= 1 && pane !== null;
  return {
    bounds: logicalBounds(rect, scale),
    visible,
    visibleRegions: visible && !desktopSurfaceFullyOccluded(surface, embeddedPanel)
      ? logicalVisibleRegions(rect, [...browserSurfaceOccluders(surface), ...(embeddedPanel ? subtractRect(rect, pane) : [])], scale) : [],
  };
}

function embeddedSurfaceViewport(surface: HTMLElement, rect: DOMRect): BrowserSurfaceRect | null {
  // The native child accepts nonnegative origins; never shift a partly offscreen child over our shell.
  if (rect.left < 0 || rect.top < 0) return null;
  let left = rect.left, top = rect.top;
  let right = Math.min(rect.right, document.documentElement.clientWidth);
  let bottom = Math.min(rect.bottom, document.documentElement.clientHeight);
  for (let ancestor = surface.parentElement; ancestor !== null; ancestor = ancestor.parentElement) {
    const style = getComputedStyle(ancestor);
    if (style.overflowX === "visible" && style.overflowY === "visible") continue;
    const box = ancestor.getBoundingClientRect();
    const scaleX = ancestor.offsetWidth > 0 ? box.width / ancestor.offsetWidth : 1;
    const scaleY = ancestor.offsetHeight > 0 ? box.height / ancestor.offsetHeight : 1;
    const innerLeft = box.left + ancestor.clientLeft * scaleX;
    const innerTop = box.top + ancestor.clientTop * scaleY;
    if (style.overflowX !== "visible") { left = Math.max(left, innerLeft); right = Math.min(right, innerLeft + ancestor.clientWidth * scaleX); }
    if (style.overflowY !== "visible") { top = Math.max(top, innerTop); bottom = Math.min(bottom, innerTop + ancestor.clientHeight * scaleY); }
  }
  return right > left && bottom > top ? { left, top, width: right - left, height: bottom - top } : null;
}

function logicalBounds(
  rect: BrowserSurfaceRect,
  uiScale: number,
): BrowserSurfaceBounds {
  return {
    x: Math.max(0, Math.round(rect.left * uiScale)),
    y: Math.max(0, Math.round(rect.top * uiScale)),
    width: Math.max(1, Math.round(rect.width * uiScale)),
    height: Math.max(1, Math.round(rect.height * uiScale)),
  };
}

const BROWSER_MAX_VISIBLE_REGIONS = 256;
const RECT_EPSILON = 0.01;

function browserSurfaceOccluders(
  surface: HTMLElement,
): ReadonlyArray<BrowserSurfaceRect> {
  const occluders: BrowserSurfaceRect[] = [];
  const owner = surface.closest<HTMLElement>(".desktop-window");
  const layer = owner?.closest<HTMLElement>(".window-layer") ?? null;
  if (owner !== null && layer !== null) {
    const ownerId = owner.dataset.windowId;
    const ownerZ = Number(owner.dataset.windowZ);
    for (const candidate of layer.querySelectorAll<HTMLElement>(
      ".desktop-window",
    )) {
      if (candidate === owner || candidate.dataset.windowId === ownerId) {
        continue;
      }
      const candidateZ = Number(candidate.dataset.windowZ);
      if (
        Number.isFinite(ownerZ) &&
        Number.isFinite(candidateZ) &&
        candidateZ <= ownerZ
      ) {
        continue;
      }
      occluders.push(candidate.getBoundingClientRect());
    }
  }

  const aiPanel = document.querySelector<HTMLElement>(
    ".conversation-floating-layer > .conversation-floating-panel",
  );
  if (aiPanel !== null) occluders.push(aiPanel.getBoundingClientRect());
  const notificationLayer = document.querySelector<HTMLElement>(
    ".notification-layer",
  );
  if (
    notificationLayer !== null &&
    document.documentElement.dataset.yichenNotificationVisible === "true"
  ) {
    occluders.push(notificationLayer.getBoundingClientRect());
  }
  return occluders;
}

/**
 * Subtract higher DOM surfaces without resizing the browser viewport. Returned
 * regions remain in viewport coordinates until the final IPC conversion.
 */
export function subtractBrowserSurfaceOccluders(
  rect: BrowserSurfaceRect,
  occluders: ReadonlyArray<BrowserSurfaceRect | null>,
): ReadonlyArray<BrowserSurfaceRect> {
  const source = validSurfaceRect(rect);
  if (source === null) return [];
  let regions: BrowserSurfaceRect[] = [source];
  for (const candidate of occluders) {
    const occluder = candidate === null ? null : validSurfaceRect(candidate);
    if (occluder === null) continue;
    regions = regions.flatMap((region) => subtractRect(region, occluder));
    if (regions.length === 0) return [];
    if (regions.length > BROWSER_MAX_VISIBLE_REGIONS * 4) return [];
    regions = mergeAdjacentRects(regions);
    if (regions.length > BROWSER_MAX_VISIBLE_REGIONS) return [];
  }
  return sortRects(regions);
}

export function visibleBrowserSurfaceRegions(
  rect: BrowserSurfaceRect,
  occluders: ReadonlyArray<BrowserSurfaceRect | null>,
  uiScale = 1,
  fullyOccluded = false,
): ReadonlyArray<BrowserSurfaceRegion> {
  if (fullyOccluded) return [];
  const scale = Number.isFinite(uiScale) && uiScale > 0 ? uiScale : 1;
  const bounds = logicalBounds(rect, scale);
  const regions = subtractBrowserSurfaceOccluders(rect, occluders);
  if (regions.length > BROWSER_MAX_VISIBLE_REGIONS) return [];
  return regions.flatMap((region) => {
    const left = clampRegionEdge(
      Math.round((region.left - rect.left) * scale),
      bounds.width,
    );
    const top = clampRegionEdge(
      Math.round((region.top - rect.top) * scale),
      bounds.height,
    );
    const right = clampRegionEdge(
      Math.round((region.left + region.width - rect.left) * scale),
      bounds.width,
    );
    const bottom = clampRegionEdge(
      Math.round((region.top + region.height - rect.top) * scale),
      bounds.height,
    );
    return right > left && bottom > top
      ? [{ x: left, y: top, width: right - left, height: bottom - top }]
      : [];
  });
}

function logicalVisibleRegions(
  rect: BrowserSurfaceRect,
  occluders: ReadonlyArray<BrowserSurfaceRect | null>,
  uiScale: number,
): ReadonlyArray<BrowserSurfaceRegion> {
  try {
    return visibleBrowserSurfaceRegions(rect, occluders, uiScale);
  } catch {
    return [];
  }
}

function subtractRect(
  source: BrowserSurfaceRect,
  occluder: BrowserSurfaceRect,
): ReadonlyArray<BrowserSurfaceRect> {
  const sourceRight = source.left + source.width;
  const sourceBottom = source.top + source.height;
  const intersectionLeft = Math.max(source.left, occluder.left);
  const intersectionTop = Math.max(source.top, occluder.top);
  const intersectionRight = Math.min(
    sourceRight,
    occluder.left + occluder.width,
  );
  const intersectionBottom = Math.min(
    sourceBottom,
    occluder.top + occluder.height,
  );
  if (
    intersectionRight - intersectionLeft <= RECT_EPSILON ||
    intersectionBottom - intersectionTop <= RECT_EPSILON
  ) {
    return [source];
  }
  return [
    rectFromEdges(source.left, source.top, sourceRight, intersectionTop),
    rectFromEdges(source.left, intersectionBottom, sourceRight, sourceBottom),
    rectFromEdges(
      source.left,
      intersectionTop,
      intersectionLeft,
      intersectionBottom,
    ),
    rectFromEdges(
      intersectionRight,
      intersectionTop,
      sourceRight,
      intersectionBottom,
    ),
  ].filter((region): region is BrowserSurfaceRect => region !== null);
}

function rectFromEdges(
  left: number,
  top: number,
  right: number,
  bottom: number,
): BrowserSurfaceRect | null {
  const width = right - left;
  const height = bottom - top;
  return width > RECT_EPSILON && height > RECT_EPSILON
    ? { left, top, width, height }
    : null;
}

function validSurfaceRect(rect: BrowserSurfaceRect): BrowserSurfaceRect | null {
  return Number.isFinite(rect.left) &&
    Number.isFinite(rect.top) &&
    Number.isFinite(rect.width) &&
    Number.isFinite(rect.height) &&
    rect.width > RECT_EPSILON &&
    rect.height > RECT_EPSILON
    ? rect
    : null;
}

function mergeAdjacentRects(
  input: ReadonlyArray<BrowserSurfaceRect>,
): BrowserSurfaceRect[] {
  const regions = [...input];
  let merged = true;
  while (merged) {
    merged = false;
    outer: for (let left = 0; left < regions.length; left += 1) {
      for (let right = left + 1; right < regions.length; right += 1) {
        const leftRegion = regions[left];
        const rightRegion = regions[right];
        if (leftRegion === undefined || rightRegion === undefined) continue;
        const combined = mergeRects(leftRegion, rightRegion);
        if (combined === null) continue;
        regions.splice(right, 1);
        regions.splice(left, 1, combined);
        merged = true;
        break outer;
      }
    }
  }
  return regions;
}

function mergeRects(
  left: BrowserSurfaceRect,
  right: BrowserSurfaceRect,
): BrowserSurfaceRect | null {
  if (
    nearlyEqual(left.top, right.top) &&
    nearlyEqual(left.height, right.height) &&
    (nearlyEqual(left.left + left.width, right.left) ||
      nearlyEqual(right.left + right.width, left.left))
  ) {
    const nextLeft = Math.min(left.left, right.left);
    return {
      left: nextLeft,
      top: left.top,
      width:
        Math.max(left.left + left.width, right.left + right.width) - nextLeft,
      height: left.height,
    };
  }
  if (
    nearlyEqual(left.left, right.left) &&
    nearlyEqual(left.width, right.width) &&
    (nearlyEqual(left.top + left.height, right.top) ||
      nearlyEqual(right.top + right.height, left.top))
  ) {
    const nextTop = Math.min(left.top, right.top);
    return {
      left: left.left,
      top: nextTop,
      width: left.width,
      height:
        Math.max(left.top + left.height, right.top + right.height) - nextTop,
    };
  }
  return null;
}

function sortRects(
  regions: ReadonlyArray<BrowserSurfaceRect>,
): BrowserSurfaceRect[] {
  return [...regions].sort(
    (left, right) =>
      left.top - right.top ||
      left.left - right.left ||
      left.height - right.height ||
      left.width - right.width,
  );
}

function nearlyEqual(left: number, right: number): boolean {
  return Math.abs(left - right) <= RECT_EPSILON;
}

function clampRegionEdge(value: number, limit: number): number {
  return Math.min(limit, Math.max(0, value));
}

function desktopUiScale(surface: HTMLElement): number {
  const raw = Number(
    surface.closest<HTMLElement>(".desktop-system")?.dataset.uiScale ?? "1",
  );
  return Number.isFinite(raw) && raw > 0 ? raw : 1;
}

export function desktopSurfaceFullyOccluded(surface: HTMLElement, embeddedPanel = false): boolean {
  const desktop = surface.closest<HTMLElement>(".desktop-system");
  const workbench = embeddedPanel ? surface.closest<HTMLElement>(".next-workbench") :
    surface.closest(".chat-browser-workspace")?.closest<HTMLElement>(".next-workbench");
  if (embeddedPanel && document.querySelector(EMBEDDED_NATIVE_PANEL_OVERLAY) !== null) return true;
  if (workbench != null) {
    if (desktop?.dataset.workbenchNativeSurfaceBlocked === "true" || workbench.dataset.workbenchOverlayOpen === "true" ||
      desktop?.querySelector('[data-native-surface-overlay="true"], dialog[open]') != null) return true;
  } else if (desktop?.dataset.nativeSurfaceBlocked === "true") return true;
  const insideUnderlay = surface.closest(".desktop-underlay") !== null;
  if (insideUnderlay && desktop?.dataset.subpageOpen === "true") return true;
  if (surface.closest(".chat-browser-workspace")?.closest(".unified-conversation")
    ?.querySelector("dialog[open]") != null) return true;
  if (
    surface.closest<HTMLElement>(".window-layer")?.dataset.layoutMode ===
    "editing"
  ) {
    return true;
  }
  return false;
}

function surfaceStatus(instance: BrowserInstanceSnapshot | null): string {
  if (instance === null) return "正在恢复浏览器实例";
  return instance.current_url === null ? "输入网址后打开网页" : "正在加载网页";
}
