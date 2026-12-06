import { publishDesktopPetSurfaceState } from "../../platform/desktop-pet-surface-runtime.js";
import {
  applyLive2dWindow,
  closeLive2dWindow,
  type Live2dSurfaceRuntimeIdentity,
  listenLive2dClosed,
  listenLive2dClosedIdentity,
  listenLive2dOverlayStatus,
  listenLive2dReady,
  live2dLifecycleSessionOwner,
} from "../../platform/live2d-runtime.js";
import type {
  Live2dOverlayRuntimeStatus,
  Live2dSettings,
} from "../live2d/contracts.js";
import { defaultLive2dSettings } from "../live2d/settings.js";
import type { AiAvatarCommitPayload } from "./contracts.js";
import { reportDesktopPetError } from "./desktop-pet-diagnostics.js";
import {
  clearDesktopPetSurfaceIntent,
  type DesktopPetSurfaceState,
  inactiveDesktopPetSurfaceState,
  resolveDesktopPetSurfaceState,
  writeDesktopPetSurfaceIntent,
} from "./desktop-pet-surface-contract.js";
import type {
  AiAvatarRuntimeAdapter,
  AiAvatarRuntimeOperationContext,
} from "./runtime-coordinator.js";
import {
  type AiAvatarRuntimeLostDetail,
  reportAiAvatarRuntimeLost,
} from "./runtime-lost.js";
import { AiAvatarSurfaceReadyGate } from "./surface-ready-gate.js";

export type DesktopPetRendererHostPort = Readonly<{
  openWindow: (settings: Live2dSettings) => Promise<void>;
  closeWindow: () => Promise<void>;
  publishSurfaceState: (state: DesktopPetSurfaceState) => Promise<void>;
  listenWindowReady: (handler: () => void) => Promise<() => void>;
  listenOverlayStatus: (
    handler: (status: Live2dOverlayRuntimeStatus) => void,
  ) => Promise<() => void>;
  listenWindowClosed: (handler: () => void) => Promise<() => void>;
  listenWindowClosedIdentity?: (
    handler: (identity: Live2dSurfaceRuntimeIdentity | null) => void,
  ) => Promise<() => void>;
}>;

export type DesktopPetRendererAdapterOptions = Readonly<{
  onBackgroundError?: (error: unknown) => void;
  onRuntimeLost?: (detail: AiAvatarRuntimeLostDetail) => void;
}>;

const DEFAULT_HOST_PORT: DesktopPetRendererHostPort = {
  openWindow: applyLive2dWindow,
  closeWindow: () => closeLive2dWindow(false),
  publishSurfaceState: publishDesktopPetSurfaceState,
  listenWindowReady: listenLive2dReady,
  listenOverlayStatus: listenLive2dOverlayStatus,
  listenWindowClosed: listenLive2dClosed,
  listenWindowClosedIdentity: listenLive2dClosedIdentity,
};

function throwIfAborted(signal: AbortSignal): void {
  if (signal.aborted) throw new Error("desktop_pet.runtime_aborted");
}

function runtimeLostReason(error: unknown): string {
  const value =
    error instanceof Error && error.message.length > 0
      ? error.message
      : "desktop_pet.runtime_lost";
  return value.slice(0, 256);
}

async function waitWithAbort<T>(
  promise: Promise<T>,
  signal: AbortSignal,
): Promise<T> {
  throwIfAborted(signal);
  let rejectAbort: ((reason: Error) => void) | null = null;
  const aborted = new Promise<never>((_, reject) => {
    rejectAbort = reject;
  });
  const onAbort = () => rejectAbort?.(new Error("desktop_pet.runtime_aborted"));
  signal.addEventListener("abort", onAbort, { once: true });
  try {
    return await Promise.race([promise, aborted]);
  } finally {
    signal.removeEventListener("abort", onAbort);
  }
}

export function desktopPetWindowSettings(
  payload: AiAvatarCommitPayload,
): Live2dSettings {
  const { settings } = payload;
  return {
    ...defaultLive2dSettings,
    enabled: true,
    alwaysOnTop: settings.alwaysOnTop,
    // Keep the reusable transparent host at a stable size. The sprite itself
    // applies the desktop-pet scale and the native input mask follows it.
    scale: 1,
    replyBubbleGeometry: settings.bubbles.replyGeometry,
    statusBubbleGeometry: settings.bubbles.statusGeometry,
    bubbleFontSize: settings.bubbles.fontSize,
    bubbleFontStyle: settings.bubbles.fontStyle,
    bubbleOpacity: settings.bubbles.opacity,
    bubbleBorderColor: settings.bubbles.borderColor,
    bubbleBackgroundColor: settings.bubbles.backgroundColor,
    bubbleDurationMs: settings.bubbles.durationMs,
  };
}

class DesktopPetRendererAdapterController {
  readonly #host: DesktopPetRendererHostPort;
  readonly #onBackgroundError: (error: unknown) => void;
  readonly #onRuntimeLost: (detail: AiAvatarRuntimeLostDetail) => void;
  #activeState: DesktopPetSurfaceState | null = null;
  #activeWindowSettings: Live2dSettings | null = null;
  #reportedLostIdentity: string | null = null;
  readonly #pendingOpens = new Set<Promise<void>>();
  readonly #readyGate = new AiAvatarSurfaceReadyGate();
  #listenerUnlisten: readonly (() => void)[] = [];
  #listenerPromise: Promise<void> | null = null;
  #listenerWanted = false;

  constructor(
    host: DesktopPetRendererHostPort,
    options: DesktopPetRendererAdapterOptions,
  ) {
    this.#host = host;
    this.#onBackgroundError =
      options.onBackgroundError ??
      ((error) => reportDesktopPetError("adapter", error));
    this.#onRuntimeLost = options.onRuntimeLost ?? reportAiAvatarRuntimeLost;
  }

  readonly adapter: AiAvatarRuntimeAdapter<AiAvatarCommitPayload> = {
    mode: "desktop_pet",
    start: (payload, context) => this.start(payload, context),
    update: (payload, context) => this.update(payload, context),
    stop: (context) => this.stop(context),
    release: (context) => this.release(context),
    forceStop: (context) => this.forceStop(context),
  };

  async start(
    payload: AiAvatarCommitPayload,
    context: AiAvatarRuntimeOperationContext,
  ): Promise<void> {
    const sessionOwner = await waitWithAbort(
      live2dLifecycleSessionOwner(),
      context.operationSignal,
    );
    const state = await waitWithAbort(
      resolveDesktopPetSurfaceState(payload, context.generation, true, {
        sessionOwner,
      }),
      context.operationSignal,
    );
    throwIfAborted(context.operationSignal);
    await this.#ensureSurfaceListeners(context.operationSignal);
    throwIfAborted(context.operationSignal);
    const renderIdentity = {
      sessionOwner: state.sessionOwner,
      generation: state.generation,
    };
    const firstFrame = this.#readyGate.wait(renderIdentity);
    this.#activeState = state;
    this.#reportedLostIdentity = null;
    const windowSettings = {
      ...desktopPetWindowSettings(payload),
      runtimeSessionOwner: state.sessionOwner,
      runtimeGeneration: state.generation,
    };
    this.#activeWindowSettings = windowSettings;
    writeDesktopPetSurfaceIntent(state);

    const openPromise = this.#openWindow(state, windowSettings);
    try {
      await waitWithAbort(openPromise, context.operationSignal);
      if (!context.isCurrent()) {
        throw new Error("desktop_pet.runtime_superseded");
      }
      await waitWithAbort(
        this.#host.publishSurfaceState(state),
        context.operationSignal,
      );
      await waitWithAbort(firstFrame, context.operationSignal);
    } catch (error) {
      this.#readyGate.cancel(
        renderIdentity,
        error instanceof Error ? error.message : "desktop_pet.runtime_failed",
      );
      if (this.#activeState?.generation === state.generation) {
        this.#activeState = null;
        this.#activeWindowSettings = null;
        this.#reportedLostIdentity = null;
        clearDesktopPetSurfaceIntent();
      }
      throw error;
    }
  }

  async update(
    payload: AiAvatarCommitPayload,
    context: AiAvatarRuntimeOperationContext,
  ): Promise<void> {
    const sessionOwner = await waitWithAbort(
      live2dLifecycleSessionOwner(),
      context.operationSignal,
    );
    const state = await waitWithAbort(
      resolveDesktopPetSurfaceState(payload, context.generation, true, {
        sessionOwner,
      }),
      context.operationSignal,
    );
    throwIfAborted(context.operationSignal);
    const previousState = this.#activeState;
    const requiresFirstFrame =
      previousState === null ||
      previousState.sessionOwner !== state.sessionOwner ||
      previousState.packBaseUrl !== state.packBaseUrl;
    if (requiresFirstFrame) {
      await this.#ensureSurfaceListeners(context.operationSignal);
    }
    const renderIdentity = {
      sessionOwner: state.sessionOwner,
      generation: state.generation,
    };
    const firstFrame = requiresFirstFrame
      ? this.#readyGate.wait(renderIdentity)
      : null;
    this.#activeState = state;
    this.#reportedLostIdentity = null;
    const windowSettings = {
      ...desktopPetWindowSettings(payload),
      runtimeSessionOwner: state.sessionOwner,
      runtimeGeneration: state.generation,
    };
    this.#activeWindowSettings = windowSettings;
    writeDesktopPetSurfaceIntent(state);
    const openPromise = this.#openWindow(state, windowSettings);
    try {
      await waitWithAbort(openPromise, context.operationSignal);
      if (!context.isCurrent()) {
        throw new Error("desktop_pet.runtime_superseded");
      }
      await waitWithAbort(
        this.#host.publishSurfaceState(state),
        context.operationSignal,
      );
      if (firstFrame !== null) {
        await waitWithAbort(firstFrame, context.operationSignal);
      }
    } catch (error) {
      this.#readyGate.cancel(
        renderIdentity,
        error instanceof Error ? error.message : "desktop_pet.runtime_failed",
      );
      if (this.#activeState?.generation === state.generation) {
        this.#activeState = null;
        this.#activeWindowSettings = null;
        this.#reportedLostIdentity = null;
        clearDesktopPetSurfaceIntent();
      }
      throw error;
    }
  }

  async stop(context: AiAvatarRuntimeOperationContext): Promise<void> {
    throwIfAborted(context.operationSignal);
    const sessionOwner = await waitWithAbort(
      live2dLifecycleSessionOwner(),
      context.operationSignal,
    );
    this.#activeState = null;
    this.#activeWindowSettings = null;
    this.#reportedLostIdentity = null;
    clearDesktopPetSurfaceIntent();
    await waitWithAbort(
      this.#host.publishSurfaceState(
        inactiveDesktopPetSurfaceState(context.generation, sessionOwner),
      ),
      context.operationSignal,
    );
  }

  async release(context: AiAvatarRuntimeOperationContext): Promise<void> {
    throwIfAborted(context.operationSignal);
    this.#activeState = null;
    this.#activeWindowSettings = null;
    this.#reportedLostIdentity = null;
    clearDesktopPetSurfaceIntent();
    this.#removeSurfaceListeners();
    await waitWithAbort(this.#host.closeWindow(), context.operationSignal);
  }

  async forceStop(context: AiAvatarRuntimeOperationContext): Promise<void> {
    const activeState = this.#activeState;
    this.#activeState = null;
    this.#activeWindowSettings = null;
    this.#reportedLostIdentity = null;
    clearDesktopPetSurfaceIntent();
    this.#removeSurfaceListeners();

    const pendingOpens = [...this.#pendingOpens];
    const errors: unknown[] = [];
    if (activeState !== null) {
      try {
        await waitWithAbort(
          this.#host.publishSurfaceState(
            inactiveDesktopPetSurfaceState(
              context.generation,
              activeState.sessionOwner,
            ),
          ),
          context.operationSignal,
        );
      } catch (error) {
        errors.push(error);
      }
    }
    try {
      await waitWithAbort(this.#host.closeWindow(), context.operationSignal);
    } catch (error) {
      errors.push(error);
    }
    if (pendingOpens.length > 0) {
      try {
        await waitWithAbort(
          Promise.allSettled(pendingOpens),
          context.operationSignal,
        );
      } catch (error) {
        errors.push(error);
        throw new AggregateError(
          errors,
          "desktop_pet.force_close_pending_open",
        );
      }
    }
    await Promise.resolve();
    try {
      await waitWithAbort(this.#host.closeWindow(), context.operationSignal);
    } catch (error) {
      errors.push(error);
    }
    if (errors.length >= 2) {
      throw new AggregateError(errors, "desktop_pet.force_close_failed");
    }
  }

  #openWindow(
    state: DesktopPetSurfaceState,
    settings: Live2dSettings,
  ): Promise<void> {
    const openPromise = this.#host.openWindow(settings);
    this.#pendingOpens.add(openPromise);
    void openPromise
      .then(() =>
        this.#reconcileAfterOpen(state.generation).catch((error: unknown) => {
          this.#onBackgroundError(error);
          const activeState = this.#activeState;
          if (activeState !== null) {
            this.#reportRuntimeLost(activeState, error);
          }
        }),
      )
      .catch((error: unknown) => {
        if (this.#activeState?.generation !== state.generation) {
          this.#onBackgroundError(error);
        }
      })
      .finally(() => {
        this.#pendingOpens.delete(openPromise);
      });
    return openPromise;
  }

  async #reconcileAfterOpen(openedGeneration: number): Promise<void> {
    const activeState = this.#activeState;
    if (activeState === null) {
      await this.#host.closeWindow();
      return;
    }
    if (activeState.generation === openedGeneration) return;

    const activeSettings = this.#activeWindowSettings;
    if (activeSettings === null) {
      await this.#host.closeWindow();
      return;
    }
    const repairGeneration = activeState.generation;
    await this.#openWindow(activeState, activeSettings);
    if (this.#activeState?.generation === repairGeneration) {
      await this.#host.publishSurfaceState(activeState);
    }
  }

  async #ensureSurfaceListeners(signal: AbortSignal): Promise<void> {
    this.#listenerWanted = true;
    if (this.#listenerUnlisten.length === 3) return;
    if (this.#listenerPromise === null) {
      this.#listenerPromise = Promise.allSettled([
        this.#host.listenWindowReady(() => {
          const state = this.#activeState;
          if (state === null) return;
          void this.#host.publishSurfaceState(state).catch((error: unknown) => {
            this.#onBackgroundError(error);
            this.#reportRuntimeLost(state, error);
          });
        }),
        this.#host.listenOverlayStatus((status) => {
          if (
            typeof status.sessionOwner !== "string" ||
            typeof status.generation !== "number"
          ) {
            return;
          }
          this.#readyGate.accept({
            sessionOwner: status.sessionOwner,
            generation: status.generation,
            status: status.status,
            ...(status.message === undefined
              ? {}
              : { message: status.message }),
          });
          if (status.status === "failed") {
            this.#reportRuntimeLost(
              {
                sessionOwner: status.sessionOwner,
                generation: status.generation,
              },
              status.message ?? "desktop_pet.surface_failed",
            );
          }
        }),
        this.#host.listenWindowClosedIdentity === undefined
          ? this.#host.listenWindowClosed(() => {
              this.#readyGate.rejectAll("desktop_pet.surface_window_closed");
            })
          : this.#host.listenWindowClosedIdentity((identity) => {
              if (identity === null) {
                return;
              }
              this.#readyGate.cancel(
                identity,
                "desktop_pet.surface_window_closed",
              );
              this.#reportRuntimeLost(
                identity,
                "desktop_pet.surface_window_closed",
              );
            }),
      ])
        .then((results) => {
          const unlisteners = results.flatMap((result) =>
            result.status === "fulfilled" ? [result.value] : [],
          );
          const failure = results.find(
            (result): result is PromiseRejectedResult =>
              result.status === "rejected",
          );
          if (failure !== undefined) {
            for (const unlisten of unlisteners) unlisten();
            throw failure.reason;
          }
          if (!this.#listenerWanted) {
            for (const unlisten of unlisteners) unlisten();
            return;
          }
          this.#listenerUnlisten = unlisteners;
        })
        .finally(() => {
          this.#listenerPromise = null;
        });
    }
    await waitWithAbort(this.#listenerPromise, signal);
  }

  #removeSurfaceListeners(): void {
    this.#listenerWanted = false;
    for (const unlisten of this.#listenerUnlisten) unlisten();
    this.#listenerUnlisten = [];
    this.#readyGate.rejectAll("desktop_pet.surface_listener_released");
  }

  #reportRuntimeLost(
    identity: Pick<DesktopPetSurfaceState, "sessionOwner" | "generation">,
    error: unknown,
  ): void {
    const activeState = this.#activeState;
    if (
      !this.#listenerWanted ||
      activeState === null ||
      activeState.sessionOwner !== identity.sessionOwner ||
      activeState.generation !== identity.generation
    ) {
      return;
    }
    const identityKey = `${identity.sessionOwner}:${identity.generation}`;
    if (this.#reportedLostIdentity === identityKey) return;
    this.#reportedLostIdentity = identityKey;
    try {
      this.#onRuntimeLost({
        mode: "desktop_pet",
        sessionOwner: identity.sessionOwner,
        generation: identity.generation,
        reason: runtimeLostReason(error),
      });
    } catch (reportError) {
      this.#onBackgroundError(reportError);
    }
  }
}

export function createDesktopPetRendererAdapter(
  host: DesktopPetRendererHostPort = DEFAULT_HOST_PORT,
  options: DesktopPetRendererAdapterOptions = {},
): AiAvatarRuntimeAdapter<AiAvatarCommitPayload> {
  return new DesktopPetRendererAdapterController(host, options).adapter;
}
