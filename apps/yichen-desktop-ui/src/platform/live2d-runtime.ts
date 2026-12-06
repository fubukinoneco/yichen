import { invoke, isTauri } from "@tauri-apps/api/core";
import { emitTo, listen, type UnlistenFn } from "@tauri-apps/api/event";
import {
  managedAvatarPackageId,
  resolveManagedAvatarModelRuntime,
} from "../modules/ai-avatar/model-library.js";
import type {
  Live2dBubbleGeometry,
  Live2dBubbleLayout,
  Live2dControl,
  Live2dControlMessage,
  Live2dOverlayRuntimeStatus,
  Live2dSettings,
  Live2dWindowInputRegion,
} from "../modules/live2d/contracts.js";
import { DEFAULT_LIVE2D_MODEL_ID } from "../modules/live2d/model-catalog.js";

export const LIVE2D_SETTINGS_EVENT = "yichen://live2d-settings";
export const LIVE2D_CONTROL_EVENT = "yichen://live2d-control";
export const LIVE2D_CLOSED_EVENT = "yichen://live2d-closed";
export const LIVE2D_READY_EVENT = "yichen://live2d-ready";
export const LIVE2D_OVERLAY_STATUS_EVENT = "yichen://live2d-overlay-status";
export const LIVE2D_SURFACE_EDIT_EVENT = "yichen://live2d-surface-edit";
export const LIVE2D_SURFACE_GEOMETRY_EVENT = "yichen://live2d-surface-geometry";
export const LIVE2D_SETTINGS_REQUEST_EVENT = "yichen://live2d-settings-request";
export const AI_AVATAR_CLOSE_REQUEST_EVENT = "yichen://ai-avatar-close-request";
const LIVE2D_BROWSER_SETTINGS_EVENT = "yichen:live2d-settings";
const LIVE2D_BROWSER_READY_EVENT = "yichen:live2d-ready";
const LIVE2D_BROWSER_OVERLAY_STATUS_EVENT = "yichen:live2d-overlay-status";
const LIVE2D_BROWSER_SURFACE_EDIT_EVENT = "yichen:live2d-surface-edit";
const LIVE2D_BROWSER_SURFACE_GEOMETRY_EVENT = "yichen:live2d-surface-geometry";
const LIVE2D_BROWSER_SETTINGS_REQUEST_EVENT = "yichen:live2d-settings-request";
const AI_AVATAR_BROWSER_CLOSE_REQUEST_EVENT = "yichen:ai-avatar-close-request";
let browserControlSequence = 0;
let surfaceEditGeneration = 0;
let lifecycleOwnerPromise: Promise<number> | null = null;
let lifecycleGeneration = 0;
let browserLifecycleSessionOwner: string | null = null;

type Live2dLifecycleRequest = Readonly<{
  owner: Promise<number>;
  generation: number;
}>;

export type Live2dBubbleSurface = "reply" | "status";
export type Live2dSurfaceRuntimeIdentity = Readonly<{
  sessionOwner: string;
  generation: number;
}>;

export function normalizeLive2dClosedIdentity(
  value: unknown,
): Live2dSurfaceRuntimeIdentity | null {
  if (value === null || typeof value !== "object") return null;
  const candidate = value as {
    sessionOwner?: unknown;
    runtimeGeneration?: unknown;
  };
  if (
    typeof candidate.sessionOwner !== "string" ||
    candidate.sessionOwner.length === 0 ||
    candidate.sessionOwner.length > 160 ||
    !Number.isSafeInteger(candidate.runtimeGeneration) ||
    (candidate.runtimeGeneration as number) <= 0
  ) {
    return null;
  }
  return Object.freeze({
    sessionOwner: candidate.sessionOwner,
    generation: candidate.runtimeGeneration as number,
  });
}

export function hasNativeLive2dRuntime(): boolean {
  return isTauri();
}

async function live2dLifecycleOwner(): Promise<number> {
  if (lifecycleOwnerPromise === null) {
    lifecycleOwnerPromise = invoke<number>("live2d_lifecycle_begin").catch(
      (error: unknown) => {
        lifecycleOwnerPromise = null;
        throw error;
      },
    );
  }
  return lifecycleOwnerPromise;
}

function browserLifecycleOwner(): string {
  if (browserLifecycleSessionOwner === null) {
    const nonce =
      typeof globalThis.crypto?.randomUUID === "function"
        ? globalThis.crypto.randomUUID()
        : `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
    browserLifecycleSessionOwner = `browser:${nonce}`;
  }
  return browserLifecycleSessionOwner;
}

export async function live2dLifecycleSessionOwner(): Promise<string> {
  return hasNativeLive2dRuntime()
    ? `native:${await live2dLifecycleOwner()}`
    : browserLifecycleOwner();
}

function beginLive2dLifecycleRequest(): Live2dLifecycleRequest {
  return {
    owner: live2dLifecycleOwner(),
    generation: ++lifecycleGeneration,
  };
}

async function invokeLive2dLifecycle(
  request: Live2dLifecycleRequest,
  command:
    | "live2d_window_apply"
    | "live2d_window_close"
    | "live2d_bubbles_apply"
    | "live2d_bubbles_close",
  args: Readonly<Record<string, unknown>>,
): Promise<void> {
  const lifecycleOwner = await request.owner;
  await invoke(command, {
    ...args,
    lifecycleOwner,
    lifecycleGeneration: request.generation,
  });
}

export async function applyLive2dWindow(
  settings: Live2dSettings,
): Promise<void> {
  if (!hasNativeLive2dRuntime()) return;
  // Reserve the native generation before managed-resource resolution. A
  // later close therefore remains newer even if this lookup finishes late.
  const request = beginLive2dLifecycleRequest();
  const runtimeModelPath =
    managedAvatarPackageId(settings.modelId) === null
      ? null
      : (await resolveManagedAvatarModelRuntime("live2d", settings.modelId))
          .entryUrl;
  await invokeLive2dLifecycle(request, "live2d_window_apply", {
    settings: { ...settings, runtimeModelPath },
  });
}

export async function applyAiAvatarBubbleWindows(
  settings: Live2dSettings,
  runtimeGeneration: number,
): Promise<void> {
  if (!hasNativeLive2dRuntime()) return;
  const request = beginLive2dLifecycleRequest();
  const sessionOwner = await live2dLifecycleSessionOwner();
  await invokeLive2dLifecycle(request, "live2d_bubbles_apply", {
    settings: {
      ...settings,
      enabled: true,
      runtimeSessionOwner: sessionOwner,
      runtimeGeneration,
      // Shared bubbles do not own the selected model or its resource URL.
      modelId: DEFAULT_LIVE2D_MODEL_ID,
      runtimeModelPath: null,
    },
  });
}

export async function closeAiAvatarBubbleWindows(): Promise<void> {
  if (!hasNativeLive2dRuntime()) return;
  const request = beginLive2dLifecycleRequest();
  await invokeLive2dLifecycle(request, "live2d_bubbles_close", {});
}

export async function closeLive2dWindow(notifyMain = false): Promise<void> {
  if (!hasNativeLive2dRuntime()) return;
  const request = beginLive2dLifecycleRequest();
  await invokeLive2dLifecycle(request, "live2d_window_close", { notifyMain });
}

export async function requestAiAvatarWindowClose(
  identity: Live2dSurfaceRuntimeIdentity,
): Promise<void> {
  const payload = {
    sessionOwner: identity.sessionOwner,
    runtimeGeneration: identity.generation,
  };
  if (normalizeLive2dClosedIdentity(payload) === null) {
    throw new Error("ai_avatar.close_identity_invalid");
  }
  if (!hasNativeLive2dRuntime()) {
    window.dispatchEvent(
      new CustomEvent(AI_AVATAR_BROWSER_CLOSE_REQUEST_EVENT, {
        detail: payload,
      }),
    );
    return;
  }
  await emitTo("main", AI_AVATAR_CLOSE_REQUEST_EVENT, payload);
}

export async function listenAiAvatarWindowCloseRequest(
  handler: (identity: Live2dSurfaceRuntimeIdentity | null) => void,
): Promise<UnlistenFn> {
  if (!hasNativeLive2dRuntime()) {
    const listener = (event: Event) =>
      handler(
        normalizeLive2dClosedIdentity((event as CustomEvent<unknown>).detail),
      );
    window.addEventListener(AI_AVATAR_BROWSER_CLOSE_REQUEST_EVENT, listener);
    return () =>
      window.removeEventListener(
        AI_AVATAR_BROWSER_CLOSE_REQUEST_EVENT,
        listener,
      );
  }
  return listen<unknown>(AI_AVATAR_CLOSE_REQUEST_EVENT, (event) => {
    handler(normalizeLive2dClosedIdentity(event.payload));
  });
}

export async function startLive2dWindowDrag(
  identity: Live2dSurfaceRuntimeIdentity,
): Promise<void> {
  if (!hasNativeLive2dRuntime()) return;
  await invoke("live2d_window_start_drag", {
    sessionOwner: identity.sessionOwner,
    runtimeGeneration: identity.generation,
  });
}

export async function setLive2dWindowInputRegion(
  identity: Live2dSurfaceRuntimeIdentity,
  region: Live2dWindowInputRegion,
): Promise<void> {
  if (!hasNativeLive2dRuntime()) return;
  await invoke("live2d_window_set_input_region", {
    sessionOwner: identity.sessionOwner,
    runtimeGeneration: identity.generation,
    region,
  });
}

export async function setLive2dSurfaceGeometry(
  geometry: Live2dBubbleGeometry,
): Promise<void> {
  if (!hasNativeLive2dRuntime()) return;
  await invoke("live2d_surface_set_geometry", { geometry });
}

export async function resetLive2dWindowPosition(): Promise<void> {
  if (!hasNativeLive2dRuntime()) return;
  await invoke("live2d_window_reset_position");
}

export async function setLive2dBubblesEditing(active: boolean): Promise<void> {
  const generation = ++surfaceEditGeneration;
  if (!hasNativeLive2dRuntime()) {
    window.dispatchEvent(
      new CustomEvent<boolean>(LIVE2D_BROWSER_SURFACE_EDIT_EVENT, {
        detail: active,
      }),
    );
    return;
  }
  let lastError: unknown = new Error("live2d.window_unavailable");
  for (const delayMs of [0, 200, 600]) {
    if (delayMs > 0) {
      await new Promise<void>((resolve) => window.setTimeout(resolve, delayMs));
    }
    if (generation !== surfaceEditGeneration) return;
    try {
      await invoke("live2d_bubbles_edit", { active });
      return;
    } catch (error) {
      lastError = error;
    }
  }
  throw lastError;
}

export async function listenLive2dBubblesEditing(
  handler: (active: boolean) => void,
): Promise<UnlistenFn> {
  if (!hasNativeLive2dRuntime()) {
    const listener = (event: Event) =>
      handler((event as CustomEvent<boolean>).detail);
    window.addEventListener(LIVE2D_BROWSER_SURFACE_EDIT_EVENT, listener);
    return () =>
      window.removeEventListener(LIVE2D_BROWSER_SURFACE_EDIT_EVENT, listener);
  }
  return listen<boolean>(LIVE2D_SURFACE_EDIT_EVENT, (event) =>
    handler(event.payload),
  );
}

export async function captureLive2dSurfaceGeometry(): Promise<Live2dBubbleGeometry> {
  if (!hasNativeLive2dRuntime()) {
    return { x: 0, y: 0, width: window.innerWidth, height: window.innerHeight };
  }
  return invoke<Live2dBubbleGeometry>("live2d_surface_geometry");
}

export async function captureLive2dBubbleLayout(): Promise<Live2dBubbleLayout> {
  if (!hasNativeLive2dRuntime()) {
    const geometry = await captureLive2dSurfaceGeometry();
    return { reply: geometry, status: geometry };
  }
  return invoke<Live2dBubbleLayout>("live2d_bubbles_geometry");
}

export async function reportLive2dBubbleLayoutDraft(
  draft: Live2dBubbleLayout,
): Promise<void> {
  if (!hasNativeLive2dRuntime()) {
    window.dispatchEvent(
      new CustomEvent<Live2dBubbleLayout>(
        LIVE2D_BROWSER_SURFACE_GEOMETRY_EVENT,
        {
          detail: draft,
        },
      ),
    );
    return;
  }
  await emitTo("main", LIVE2D_SURFACE_GEOMETRY_EVENT, draft);
}

export async function listenLive2dBubbleLayoutDraft(
  handler: (draft: Live2dBubbleLayout) => void,
): Promise<UnlistenFn> {
  if (!hasNativeLive2dRuntime()) {
    const listener = (event: Event) =>
      handler((event as CustomEvent<Live2dBubbleLayout>).detail);
    window.addEventListener(LIVE2D_BROWSER_SURFACE_GEOMETRY_EVENT, listener);
    return () =>
      window.removeEventListener(
        LIVE2D_BROWSER_SURFACE_GEOMETRY_EVENT,
        listener,
      );
  }
  return listen<Live2dBubbleLayout>(LIVE2D_SURFACE_GEOMETRY_EVENT, (event) =>
    handler(event.payload),
  );
}

export async function requestLive2dSettingsUpdate(
  settings: Live2dSettings,
): Promise<void> {
  if (!hasNativeLive2dRuntime()) {
    window.dispatchEvent(
      new CustomEvent<Live2dSettings>(LIVE2D_BROWSER_SETTINGS_REQUEST_EVENT, {
        detail: settings,
      }),
    );
    return;
  }
  await emitTo("main", LIVE2D_SETTINGS_REQUEST_EVENT, settings);
}

export async function listenLive2dSettingsUpdateRequest(
  handler: (settings: Live2dSettings) => void,
): Promise<UnlistenFn> {
  if (!hasNativeLive2dRuntime()) {
    const listener = (event: Event) =>
      handler((event as CustomEvent<Live2dSettings>).detail);
    window.addEventListener(LIVE2D_BROWSER_SETTINGS_REQUEST_EVENT, listener);
    return () =>
      window.removeEventListener(
        LIVE2D_BROWSER_SETTINGS_REQUEST_EVENT,
        listener,
      );
  }
  return listen<Live2dSettings>(LIVE2D_SETTINGS_REQUEST_EVENT, (event) =>
    handler(event.payload),
  );
}

export async function hideLive2dSurface(): Promise<void> {
  if (!hasNativeLive2dRuntime()) return;
  await invoke("live2d_surface_hide");
}

export async function publishLive2dControl(
  control: Live2dControl,
): Promise<void> {
  if (!hasNativeLive2dRuntime()) {
    browserControlSequence += 1;
    window.dispatchEvent(
      new CustomEvent<Live2dControlMessage>(LIVE2D_CONTROL_EVENT, {
        detail: { sequence: browserControlSequence, control },
      }),
    );
    return;
  }
  await invoke("live2d_window_control", { control });
}

/** Sent only after the overlay has installed its control listener. */
export async function announceLive2dReady(): Promise<void> {
  if (!hasNativeLive2dRuntime()) {
    window.dispatchEvent(new Event(LIVE2D_BROWSER_READY_EVENT));
    return;
  }
  await invoke("live2d_window_ready");
}

export async function listenLive2dSettings(
  handler: (settings: Live2dSettings) => void,
): Promise<UnlistenFn> {
  if (!hasNativeLive2dRuntime()) {
    const listener = (event: Event) =>
      handler((event as CustomEvent<Live2dSettings>).detail);
    window.addEventListener(LIVE2D_BROWSER_SETTINGS_EVENT, listener);
    return () =>
      window.removeEventListener(LIVE2D_BROWSER_SETTINGS_EVENT, listener);
  }
  return listen<Live2dSettings>(LIVE2D_SETTINGS_EVENT, (event) =>
    handler(event.payload),
  );
}

export async function listenLive2dControl(
  handler: (message: Live2dControlMessage) => void,
): Promise<UnlistenFn> {
  if (!hasNativeLive2dRuntime()) {
    const listener = (event: Event) =>
      handler((event as CustomEvent<Live2dControlMessage>).detail);
    window.addEventListener(LIVE2D_CONTROL_EVENT, listener);
    return () => window.removeEventListener(LIVE2D_CONTROL_EVENT, listener);
  }
  return listen<Live2dControlMessage>(LIVE2D_CONTROL_EVENT, (event) =>
    handler(event.payload),
  );
}

export async function reportLive2dOverlayStatus(
  status: Live2dOverlayRuntimeStatus,
): Promise<void> {
  if (!hasNativeLive2dRuntime()) {
    window.dispatchEvent(
      new CustomEvent<Live2dOverlayRuntimeStatus>(
        LIVE2D_BROWSER_OVERLAY_STATUS_EVENT,
        { detail: status },
      ),
    );
    return;
  }
  await emitTo("main", LIVE2D_OVERLAY_STATUS_EVENT, status);
}

export async function listenLive2dOverlayStatus(
  handler: (status: Live2dOverlayRuntimeStatus) => void,
): Promise<UnlistenFn> {
  if (!hasNativeLive2dRuntime()) {
    const listener = (event: Event) =>
      handler((event as CustomEvent<Live2dOverlayRuntimeStatus>).detail);
    window.addEventListener(LIVE2D_BROWSER_OVERLAY_STATUS_EVENT, listener);
    return () =>
      window.removeEventListener(LIVE2D_BROWSER_OVERLAY_STATUS_EVENT, listener);
  }
  return listen<Live2dOverlayRuntimeStatus>(
    LIVE2D_OVERLAY_STATUS_EVENT,
    (event) => handler(event.payload),
  );
}

export async function listenLive2dClosed(
  handler: () => void,
): Promise<UnlistenFn> {
  if (!hasNativeLive2dRuntime()) return () => undefined;
  return listen(LIVE2D_CLOSED_EVENT, handler);
}

export async function listenLive2dClosedIdentity(
  handler: (identity: Live2dSurfaceRuntimeIdentity | null) => void,
): Promise<UnlistenFn> {
  if (!hasNativeLive2dRuntime()) return () => undefined;
  return listen<unknown>(LIVE2D_CLOSED_EVENT, (event) => {
    handler(normalizeLive2dClosedIdentity(event.payload));
  });
}

export async function listenLive2dReady(
  handler: () => void,
): Promise<UnlistenFn> {
  if (!hasNativeLive2dRuntime()) {
    window.addEventListener(LIVE2D_BROWSER_READY_EVENT, handler);
    return () =>
      window.removeEventListener(LIVE2D_BROWSER_READY_EVENT, handler);
  }
  return listen(LIVE2D_READY_EVENT, handler);
}
