import { isTauri } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

import type {
  BrowserBlockedPopupNotice,
  BrowserCloseRequest,
  BrowserCreateRequest,
  BrowserExecutionReconcileRequest,
  BrowserExecutionReconcileResult,
  BrowserInstanceSnapshot,
  BrowserNavigateRequest,
  BrowserPopupBlockedRequest,
  BrowserRefreshRequest,
  BrowserRestoreRequest,
  BrowserRuntimeSnapshot,
  BrowserSnapshotRequest,
  BrowserSurfaceActionResult,
  BrowserSurfaceBounds,
  BrowserSurfaceRegion,
  BrowserSurfaceReleaseRequest,
  BrowserSurfaceSyncRequest,
  BrowserSurfaceUnloadRequest,
} from "../../../../.tmp/yichen-contracts/index.js";
import { invokeDesktopCommand } from "./ipc-client.js";

const BROWSER_SNAPSHOT_COMMAND = "browser.snapshot";
const BROWSER_CREATE_COMMAND = "browser.create";
const BROWSER_RESTORE_COMMAND = "browser.restore";
const BROWSER_NAVIGATE_COMMAND = "browser.navigate";
const BROWSER_REFRESH_COMMAND = "browser.refresh";
const BROWSER_CLOSE_COMMAND = "browser.close";
const BROWSER_END_CONTROLLED_INSTANCE_COMMAND = "browser.end_controlled_instance";
const BROWSER_POPUP_BLOCKED_COMMAND = "browser.popup_blocked";
const BROWSER_SURFACE_SYNC_COMMAND = "browser.surface_sync";
const BROWSER_SURFACE_RELEASE_COMMAND = "browser.surface_release";
const BROWSER_SURFACE_UNLOAD_COMMAND = "browser.surface_unload";
const BROWSER_EXECUTION_RECONCILE_COMMAND = "browser.execution_reconcile";
const BROWSER_SERVICE_SITE_POLICY_SNAPSHOT_COMMAND =
  "browser.service.site_policy_snapshot";
const BROWSER_SERVICE_SITE_POLICY_SET_COMMAND =
  "browser.service.site_policy_set";
const BROWSER_SERVICE_SITE_POLICY_DELETE_COMMAND =
  "browser.service.site_policy_delete";
const BROWSER_RUNTIME_CHANGED_CHANNEL = "browser:runtime-changed";
const BROWSER_SURFACE_FOCUSED_CHANNEL = "browser:surface-focused";
export const BROWSER_WINDOW_OPEN_REQUEST_CHANNEL =
  "browser:window-open-request";
const BROWSER_MAX_URL_CHARS = 2_048;

export interface BrowserRuntimePort {
  snapshot(): Promise<BrowserRuntimeSnapshot>;
  create(initialUrl: string | null): Promise<BrowserRuntimeSnapshot>;
  restore(
    browserInstanceId: string,
    initialUrl: string | null,
  ): Promise<BrowserRuntimeSnapshot>;
  navigate(
    browserInstanceId: string,
    url: string,
  ): Promise<BrowserRuntimeSnapshot>;
  refresh(browserInstanceId: string): Promise<BrowserRuntimeSnapshot>;
  close(browserInstanceId: string): Promise<BrowserRuntimeSnapshot>;
  endControlledInstance?(browserInstanceId: string): Promise<BrowserRuntimeSnapshot>;
  popupBlocked(
    browserInstanceId: string,
    requestedUrl: string | null,
  ): Promise<BrowserBlockedPopupNotice>;
  syncSurface(
    browserInstanceId: string,
    surfaceSessionId: string,
    bounds: BrowserSurfaceBounds,
    opacityPercent: number,
    visible: boolean,
    visibleRegions: ReadonlyArray<BrowserSurfaceRegion>,
  ): Promise<BrowserSurfaceActionResult>;
  releaseSurface(
    browserInstanceId: string,
    surfaceSessionId: string,
  ): Promise<BrowserSurfaceActionResult>;
  unloadSurface(browserInstanceId: string): Promise<BrowserSurfaceActionResult>;
  reconcileExecution(
    runningBrowserInstanceIds: ReadonlyArray<string>,
  ): Promise<BrowserExecutionReconcileResult>;
  subscribe(
    listener: (snapshot: BrowserRuntimeSnapshot) => void,
  ): Promise<UnlistenFn>;
  subscribeSurfaceFocus(
    listener: (browserInstanceId: string) => void,
  ): Promise<UnlistenFn>;
  subscribeWindowOpenRequest(
    listener: (snapshot: BrowserInstanceSnapshot) => void,
  ): Promise<UnlistenFn>;
}

export type BrowserSurfaceRuntime = Pick<BrowserRuntimePort,
  "snapshot" | "subscribe" | "subscribeSurfaceFocus" | "navigate" | "syncSurface" | "releaseSurface"
> & Partial<Pick<BrowserRuntimePort, "restore">>;

export const browserRuntime: BrowserRuntimePort = {
  snapshot() {
    return invokeDesktopCommand<BrowserSnapshotRequest, BrowserRuntimeSnapshot>(
      "browser_snapshot",
      BROWSER_SNAPSHOT_COMMAND,
      {},
    );
  },

  create(initialUrl) {
    return invokeDesktopCommand<BrowserCreateRequest, BrowserRuntimeSnapshot>(
      "browser_create",
      BROWSER_CREATE_COMMAND,
      { initial_url: emptyToNull(initialUrl) },
    );
  },

  restore(browserInstanceId, initialUrl) {
    return invokeDesktopCommand<BrowserRestoreRequest, BrowserRuntimeSnapshot>(
      "browser_restore",
      BROWSER_RESTORE_COMMAND,
      {
        browser_instance_id: browserInstanceId,
        initial_url: emptyToNull(initialUrl),
      },
    );
  },

  navigate(browserInstanceId, url) {
    return invokeDesktopCommand<BrowserNavigateRequest, BrowserRuntimeSnapshot>(
      "browser_navigate",
      BROWSER_NAVIGATE_COMMAND,
      { browser_instance_id: browserInstanceId, url },
    );
  },

  refresh(browserInstanceId) {
    return invokeDesktopCommand<BrowserRefreshRequest, BrowserRuntimeSnapshot>(
      "browser_refresh",
      BROWSER_REFRESH_COMMAND,
      { browser_instance_id: browserInstanceId },
    );
  },

  close(browserInstanceId) {
    return invokeDesktopCommand<BrowserCloseRequest, BrowserRuntimeSnapshot>(
      "browser_close",
      BROWSER_CLOSE_COMMAND,
      { browser_instance_id: browserInstanceId },
    );
  },

  endControlledInstance(browserInstanceId) {
    return invokeDesktopCommand<BrowserCloseRequest, BrowserRuntimeSnapshot>(
      "browser_end_controlled_instance",
      BROWSER_END_CONTROLLED_INSTANCE_COMMAND,
      { browser_instance_id: browserInstanceId },
    );
  },

  popupBlocked(browserInstanceId, requestedUrl) {
    return invokeDesktopCommand<
      BrowserPopupBlockedRequest,
      BrowserBlockedPopupNotice
    >("browser_popup_blocked", BROWSER_POPUP_BLOCKED_COMMAND, {
      browser_instance_id: browserInstanceId,
      requested_url: emptyToNull(requestedUrl),
    });
  },

  syncSurface(
    browserInstanceId,
    surfaceSessionId,
    bounds,
    opacityPercent,
    visible,
    visibleRegions,
  ) {
    return invokeDesktopCommand<
      BrowserSurfaceSyncRequest,
      BrowserSurfaceActionResult
    >("browser_surface_sync", BROWSER_SURFACE_SYNC_COMMAND, {
      browser_instance_id: browserInstanceId,
      surface_session_id: surfaceSessionId,
      bounds,
      opacity_percent: normalizeBrowserSurfaceOpacityPercent(opacityPercent),
      visible,
      visible_regions: [...visibleRegions],
    } as BrowserSurfaceSyncRequest);
  },

  releaseSurface(browserInstanceId, surfaceSessionId) {
    return invokeDesktopCommand<
      BrowserSurfaceReleaseRequest,
      BrowserSurfaceActionResult
    >("browser_surface_release", BROWSER_SURFACE_RELEASE_COMMAND, {
      browser_instance_id: browserInstanceId,
      surface_session_id: surfaceSessionId,
    });
  },

  unloadSurface(browserInstanceId) {
    return invokeDesktopCommand<
      BrowserSurfaceUnloadRequest,
      BrowserSurfaceActionResult
    >("browser_surface_unload", BROWSER_SURFACE_UNLOAD_COMMAND, {
      browser_instance_id: browserInstanceId,
    });
  },

  reconcileExecution(runningBrowserInstanceIds) {
    return invokeDesktopCommand<
      BrowserExecutionReconcileRequest,
      BrowserExecutionReconcileResult
    >("browser_execution_reconcile", BROWSER_EXECUTION_RECONCILE_COMMAND, {
      running_browser_instance_ids: [...runningBrowserInstanceIds],
    });
  },

  async subscribe(listener) {
    if (!isTauri()) return () => undefined;
    return listen<BrowserRuntimeSnapshot>(
      BROWSER_RUNTIME_CHANGED_CHANNEL,
      ({ payload }) => listener(payload),
    );
  },

  async subscribeSurfaceFocus(listener) {
    if (!isTauri()) return () => undefined;
    return listen<string>(BROWSER_SURFACE_FOCUSED_CHANNEL, ({ payload }) => {
      if (typeof payload === "string") listener(payload);
    });
  },

  async subscribeWindowOpenRequest(listener) {
    if (!isTauri()) return () => undefined;
    return listen<BrowserInstanceSnapshot>(
      BROWSER_WINDOW_OPEN_REQUEST_CHANNEL,
      ({ payload }) => listener(payload),
    );
  },
};

export type BrowserSitePolicy =
  | "allowed"
  | "observe_only"
  | "user_action_required"
  | "denied";

export type BrowserSitePolicySnapshot = Readonly<{
  schema_version: number;
  generation: number;
  policies: Readonly<Record<string, BrowserSitePolicy>>;
}>;

type BrowserSitePolicySetRequest = Readonly<{
  expected_generation: number;
  origin: string;
  policy: BrowserSitePolicy;
}>;

type BrowserSitePolicyDeleteRequest = Readonly<{
  expected_generation: number;
  origin: string;
}>;

export const browserServiceSettingsRuntime = {
  snapshot(): Promise<BrowserSitePolicySnapshot> {
    return invokeDesktopCommand<
      Record<string, never>,
      BrowserSitePolicySnapshot
    >(
      "browser_service_site_policy_snapshot",
      BROWSER_SERVICE_SITE_POLICY_SNAPSHOT_COMMAND,
      {},
    );
  },

  set(
    expectedGeneration: number,
    origin: string,
    policy: BrowserSitePolicy,
  ): Promise<BrowserSitePolicySnapshot> {
    return invokeDesktopCommand<
      BrowserSitePolicySetRequest,
      BrowserSitePolicySnapshot
    >(
      "browser_service_site_policy_set",
      BROWSER_SERVICE_SITE_POLICY_SET_COMMAND,
      {
        expected_generation: expectedGeneration,
        origin,
        policy,
      },
    );
  },

  async delete(
    expectedGeneration: number,
    origin: string,
  ): Promise<BrowserSitePolicySnapshot> {
    const result = await invokeDesktopCommand<
      BrowserSitePolicyDeleteRequest,
      Readonly<{ deleted: boolean; snapshot: BrowserSitePolicySnapshot }>
    >(
      "browser_service_site_policy_delete",
      BROWSER_SERVICE_SITE_POLICY_DELETE_COMMAND,
      { expected_generation: expectedGeneration, origin },
    );
    return result.snapshot;
  },
};

export function normalizeBrowserSurfaceOpacityPercent(value: number): number {
  return Number.isFinite(value)
    ? Math.max(20, Math.min(100, Math.round(value)))
    : 100;
}

export function hasNativeBrowserRuntime(): boolean {
  return isTauri();
}

export function normalizeBrowserAddress(value: string): string {
  const trimmed = value.trim();
  if (trimmed.length === 0) {
    throw new Error("browser.address_empty");
  }

  const explicitScheme = /^([A-Za-z][A-Za-z0-9+.-]*):/.exec(trimmed)?.[1];
  if (
    explicitScheme !== undefined &&
    !matchesHttpScheme(explicitScheme) &&
    !(
      explicitScheme.toLowerCase() === "localhost" &&
      /^localhost:\d/.test(trimmed)
    )
  ) {
    throw new Error("browser.address_scheme_not_allowed");
  }

  const candidate =
    explicitScheme === undefined || explicitScheme.toLowerCase() === "localhost"
      ? `https://${trimmed}`
      : trimmed;
  let parsed: URL;
  try {
    parsed = new URL(candidate);
  } catch {
    throw new Error("browser.address_invalid");
  }
  if (!matchesHttpScheme(parsed.protocol.slice(0, -1))) {
    throw new Error("browser.address_scheme_not_allowed");
  }
  if (parsed.href.length > BROWSER_MAX_URL_CHARS) {
    throw new Error("browser.address_too_long");
  }
  return parsed.href;
}

function emptyToNull(value: string | null): string | null {
  if (value === null) return null;
  const trimmed = value.trim();
  return trimmed.length === 0 ? null : trimmed;
}

function matchesHttpScheme(value: string): boolean {
  const lower = value.toLowerCase();
  return lower === "http" || lower === "https";
}
