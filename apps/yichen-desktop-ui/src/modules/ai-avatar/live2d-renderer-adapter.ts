import {
  applyLive2dWindow,
  closeLive2dWindow,
  type Live2dSurfaceRuntimeIdentity,
  listenLive2dClosed,
  listenLive2dClosedIdentity,
  listenLive2dOverlayStatus,
  live2dLifecycleSessionOwner,
} from "../../platform/live2d-runtime.js";
import type {
  Live2dOverlayRuntimeStatus,
  Live2dSettings,
} from "../live2d/contracts.js";
import type { AiAvatarCommitPayload } from "./contracts.js";
import {
  managedAvatarPackageId,
  resolveManagedAvatarModelRuntime,
} from "./model-library.js";
import type {
  AiAvatarRuntimeAdapter,
  AiAvatarRuntimeOperationContext,
} from "./runtime-coordinator.js";
import {
  type AiAvatarRuntimeLostDetail,
  reportAiAvatarRuntimeLost,
} from "./runtime-lost.js";
import { AiAvatarSurfaceReadyGate } from "./surface-ready-gate.js";

export type Live2dRendererHostPort = Readonly<{
  applyWindow: (settings: Live2dSettings) => Promise<void>;
  closeWindow: () => Promise<void>;
  listenOverlayStatus: (
    handler: (status: Live2dOverlayRuntimeStatus) => void,
  ) => Promise<() => void>;
  listenWindowClosed: (handler: () => void) => Promise<() => void>;
  listenWindowClosedIdentity?: (
    handler: (identity: Live2dSurfaceRuntimeIdentity | null) => void,
  ) => Promise<() => void>;
}>;

export type Live2dSettingsResolver = (
  payload: AiAvatarCommitPayload,
) => Live2dSettings;

export type Live2dRendererAdapterOptions = Readonly<{
  onRuntimeLost?: (detail: AiAvatarRuntimeLostDetail) => void;
  resolveManagedRuntime?: typeof resolveManagedAvatarModelRuntime;
}>;

const DEFAULT_HOST_PORT: Live2dRendererHostPort = {
  applyWindow: applyLive2dWindow,
  closeWindow: () => closeLive2dWindow(false),
  listenOverlayStatus: listenLive2dOverlayStatus,
  listenWindowClosed: listenLive2dClosed,
  listenWindowClosedIdentity: listenLive2dClosedIdentity,
};

function throwIfAborted(signal: AbortSignal): void {
  if (signal.aborted) throw new Error("live2d.runtime_aborted");
}

function runtimeLostReason(value: unknown): string {
  const reason =
    typeof value === "string" && value.length > 0
      ? value
      : value instanceof Error && value.message.length > 0
        ? value.message
        : "live2d.runtime_lost";
  return reason.slice(0, 256);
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
  const onAbort = () => rejectAbort?.(new Error("live2d.runtime_aborted"));
  signal.addEventListener("abort", onAbort, { once: true });
  try {
    return await Promise.race([promise, aborted]);
  } finally {
    signal.removeEventListener("abort", onAbort);
  }
}

class Live2dRendererAdapterController {
  readonly #host: Live2dRendererHostPort;
  readonly #resolveBaseSettings: Live2dSettingsResolver;
  readonly #resolveManagedRuntime: typeof resolveManagedAvatarModelRuntime;
  readonly #onRuntimeLost: (detail: AiAvatarRuntimeLostDetail) => void;
  readonly #pendingApplies = new Set<Promise<void>>();
  readonly #readyGate = new AiAvatarSurfaceReadyGate();
  #activeGeneration: number | null = null;
  #activeSettings: Live2dSettings | null = null;
  #reportedLostIdentity: string | null = null;
  #listenerPromise: Promise<void> | null = null;
  #listenerWanted = false;
  #listenerUnlisten: readonly (() => void)[] = [];

  constructor(
    resolveSettings: Live2dSettingsResolver,
    host: Live2dRendererHostPort,
    options: Live2dRendererAdapterOptions,
  ) {
    this.#resolveBaseSettings = resolveSettings;
    this.#resolveManagedRuntime =
      options.resolveManagedRuntime ?? resolveManagedAvatarModelRuntime;
    this.#host = host;
    this.#onRuntimeLost = options.onRuntimeLost ?? reportAiAvatarRuntimeLost;
  }

  readonly adapter: AiAvatarRuntimeAdapter<AiAvatarCommitPayload> = {
    mode: "live2d",
    start: (payload, context) => this.apply(payload, context),
    update: (payload, context) => this.apply(payload, context),
    stop: (context) => this.stop(context),
    release: (context) => this.release(context),
    forceStop: (context) => this.forceStop(context),
  };

  async apply(
    payload: AiAvatarCommitPayload,
    context: AiAvatarRuntimeOperationContext,
  ): Promise<void> {
    if (
      context.runtime.effectiveMode !== "live2d" ||
      context.runtime.backend?.effectiveBackend !== "gpu"
    ) {
      throw new Error("live2d.runtime_selection_invalid");
    }
    throwIfAborted(context.operationSignal);
    const sessionOwner = await waitWithAbort(
      live2dLifecycleSessionOwner(),
      context.operationSignal,
    );
    const baseSettings = this.#resolveBaseSettings(payload);
    const managedPackageId = managedAvatarPackageId(baseSettings.modelId);
    const runtimeModelPath =
      managedPackageId === null
        ? null
        : (
            await waitWithAbort(
              this.#resolveManagedRuntime("live2d", baseSettings.modelId),
              context.operationSignal,
            )
          ).entryUrl;
    throwIfAborted(context.operationSignal);
    const settings = {
      ...baseSettings,
      enabled: true,
      runtimeModelPath,
      runtimeSessionOwner: sessionOwner,
      runtimeGeneration: context.generation,
    };
    const renderIdentity = {
      sessionOwner,
      generation: context.generation,
    };
    const requiresFirstFrame =
      this.#activeSettings === null ||
      this.#activeSettings.modelId !== settings.modelId ||
      this.#activeSettings.runtimeModelPath !== settings.runtimeModelPath ||
      this.#activeSettings.idleMotion !== settings.idleMotion;
    if (requiresFirstFrame) {
      await this.#ensureSurfaceListeners(context.operationSignal);
    }
    const firstFrame = requiresFirstFrame
      ? this.#readyGate.wait(renderIdentity)
      : null;
    this.#activeGeneration = context.generation;
    const applyPromise = this.#host.applyWindow(settings);
    this.#pendingApplies.add(applyPromise);
    void applyPromise
      .catch(() => undefined)
      .finally(() => {
        this.#pendingApplies.delete(applyPromise);
      });
    try {
      await waitWithAbort(applyPromise, context.operationSignal);
      if (firstFrame !== null) {
        await waitWithAbort(firstFrame, context.operationSignal);
      }
      if (!context.isCurrent()) {
        throw new Error("live2d.runtime_superseded");
      }
      this.#activeSettings = settings;
      this.#reportedLostIdentity = null;
    } catch (error) {
      this.#readyGate.cancel(
        renderIdentity,
        error instanceof Error ? error.message : "live2d.runtime_failed",
      );
      if (this.#activeGeneration === context.generation) {
        this.#activeGeneration = null;
        this.#activeSettings = null;
        this.#reportedLostIdentity = null;
      }
      throw error;
    }
  }

  async stop(context: AiAvatarRuntimeOperationContext): Promise<void> {
    throwIfAborted(context.operationSignal);
    this.#activeGeneration = null;
    this.#activeSettings = null;
    this.#reportedLostIdentity = null;
    await waitWithAbort(this.#host.closeWindow(), context.operationSignal);
  }

  async release(context: AiAvatarRuntimeOperationContext): Promise<void> {
    throwIfAborted(context.operationSignal);
    this.#activeGeneration = null;
    this.#activeSettings = null;
    this.#reportedLostIdentity = null;
    this.#removeSurfaceListeners();
  }

  async forceStop(context: AiAvatarRuntimeOperationContext): Promise<void> {
    this.#activeGeneration = null;
    this.#activeSettings = null;
    this.#reportedLostIdentity = null;
    this.#removeSurfaceListeners();
    const pendingApplies = [...this.#pendingApplies];
    const errors: unknown[] = [];
    try {
      await waitWithAbort(this.#host.closeWindow(), context.operationSignal);
    } catch (error) {
      errors.push(error);
    }
    if (pendingApplies.length > 0) {
      try {
        await waitWithAbort(
          Promise.allSettled(pendingApplies),
          context.operationSignal,
        );
      } catch (error) {
        errors.push(error);
        throw new AggregateError(errors, "live2d.force_close_pending_apply");
      }
    }
    await Promise.resolve();
    try {
      await waitWithAbort(this.#host.closeWindow(), context.operationSignal);
    } catch (error) {
      errors.push(error);
    }
    if (errors.length >= 2) {
      throw new AggregateError(errors, "live2d.force_close_failed");
    }
  }

  async #ensureSurfaceListeners(signal: AbortSignal): Promise<void> {
    this.#listenerWanted = true;
    if (this.#listenerUnlisten.length === 2) return;
    if (this.#listenerPromise === null) {
      this.#listenerPromise = Promise.allSettled([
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
              status.sessionOwner,
              status.generation,
              status.message ?? "live2d.surface_failed",
            );
          }
        }),
        this.#host.listenWindowClosedIdentity === undefined
          ? this.#host.listenWindowClosed(() => {
              this.#readyGate.rejectAll("live2d.surface_window_closed");
            })
          : this.#host.listenWindowClosedIdentity((identity) => {
              if (identity === null) {
                return;
              }
              this.#readyGate.cancel(identity, "live2d.surface_window_closed");
              this.#reportRuntimeLost(
                identity.sessionOwner,
                identity.generation,
                "live2d.surface_window_closed",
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
    this.#readyGate.rejectAll("live2d.surface_listener_released");
  }

  #reportRuntimeLost(
    sessionOwner: string,
    generation: number,
    reason: unknown,
  ): void {
    const settings = this.#activeSettings;
    if (
      !this.#listenerWanted ||
      settings === null ||
      this.#activeGeneration !== generation ||
      settings.runtimeSessionOwner !== sessionOwner ||
      settings.runtimeGeneration !== generation
    ) {
      return;
    }
    const identityKey = `${sessionOwner}:${generation}`;
    if (this.#reportedLostIdentity === identityKey) return;
    this.#reportedLostIdentity = identityKey;
    this.#onRuntimeLost({
      mode: "live2d",
      sessionOwner,
      generation,
      reason: runtimeLostReason(reason),
    });
  }
}

export function createLive2dRendererAdapter(
  resolveSettings: Live2dSettingsResolver,
  host: Live2dRendererHostPort = DEFAULT_HOST_PORT,
  options: Live2dRendererAdapterOptions = {},
): AiAvatarRuntimeAdapter<AiAvatarCommitPayload> {
  return new Live2dRendererAdapterController(resolveSettings, host, options)
    .adapter;
}
