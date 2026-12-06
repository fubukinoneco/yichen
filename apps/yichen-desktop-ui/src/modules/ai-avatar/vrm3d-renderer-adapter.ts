import { closeAiAvatarBubbleWindows } from "../../platform/live2d-runtime.js";
import {
  forceStopVrm3dRuntime,
  publishVrm3dAction,
  queryVrm3dRuntimeStatus,
  setVrm3dMouth,
  startVrm3dRuntime,
  stopVrm3dRuntime,
  type Vrm3dFixedAction,
  type Vrm3dRuntimeStatus,
  type Vrm3dStartRequest,
  type Vrm3dStartResult,
  type Vrm3dStopResult,
} from "../../platform/vrm3d-runtime.js";
import type { AiAvatarCommitPayload } from "./contracts.js";
import type {
  AiAvatarRuntimeAdapter,
  AiAvatarRuntimeOperationContext,
} from "./runtime-coordinator.js";
import {
  clearVerifiedVrm3dControlProfile,
  registerVerifiedVrm3dControlProfile,
} from "./vrm3d-control-profile.js";

export type Vrm3dRendererHostPort = Readonly<{
  start: (request: Vrm3dStartRequest) => Promise<Vrm3dStartResult>;
  stop: (sessionOwner: string) => Promise<Vrm3dStopResult>;
  forceStop: (sessionOwner: string) => Promise<Vrm3dStopResult>;
  action: (sessionOwner: string, action: Vrm3dFixedAction) => Promise<void>;
  mouth: (sessionOwner: string, open: boolean) => Promise<void>;
  status: () => Promise<Vrm3dRuntimeStatus>;
  closeBubbles: () => Promise<void>;
}>;

const DEFAULT_HOST_PORT: Vrm3dRendererHostPort = {
  start: startVrm3dRuntime,
  stop: stopVrm3dRuntime,
  forceStop: forceStopVrm3dRuntime,
  action: publishVrm3dAction,
  mouth: setVrm3dMouth,
  status: queryVrm3dRuntimeStatus,
  closeBubbles: closeAiAvatarBubbleWindows,
};

export const VRM3D_RUNTIME_LOST_EVENT = "yichen:vrm3d-runtime-lost";
const HEALTH_POLL_INTERVAL_MS = 2_500;
const HEALTH_POLL_TIMEOUT_MS = 1_000;
let currentController: Vrm3dRendererAdapterController | null = null;

export type Vrm3dRuntimeLostDetail = Readonly<{
  generation: number;
  sessionOwner: string;
  modelId: string | null;
}>;

export type Vrm3dRendererAdapterOptions = Readonly<{
  healthPollIntervalMs?: number;
  healthPollTimeoutMs?: number;
  onRuntimeLost?: (detail: Vrm3dRuntimeLostDetail) => void;
}>;

function boundedHealthDelay(
  value: number | undefined,
  fallback: number,
): number {
  if (value === undefined) return fallback;
  if (!Number.isFinite(value)) return fallback;
  return Math.max(5, Math.min(60_000, Math.round(value)));
}

function throwIfAborted(signal: AbortSignal): void {
  if (signal.aborted) throw new Error("ai_avatar.vrm3d_runtime_aborted");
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
  const onAbort = () =>
    rejectAbort?.(new Error("ai_avatar.vrm3d_runtime_aborted"));
  signal.addEventListener("abort", onAbort, { once: true });
  try {
    return await Promise.race([promise, aborted]);
  } finally {
    signal.removeEventListener("abort", onAbort);
  }
}

function runtimeRequest(
  payload: AiAvatarCommitPayload,
  sessionOwner: string,
): Vrm3dStartRequest {
  const settings = payload.settings.modeSettings.vrm3d;
  const backend = payload.runtime.backend?.effectiveBackend;
  if (payload.runtime.effectiveMode !== "vrm3d" || backend === undefined) {
    throw new Error("ai_avatar.vrm3d_runtime_selection_invalid");
  }
  return {
    sessionOwner,
    modelId: settings.modelId,
    backend,
    quality: settings.quality,
    scale: settings.scale,
    idleMotion: settings.idleMotion,
    fixedMouthAnimation: settings.fixedMouthAnimation,
    alwaysOnTop: payload.settings.alwaysOnTop,
    springBones: false,
    pointerTracking: false,
  };
}

class Vrm3dRendererAdapterController {
  readonly #host: Vrm3dRendererHostPort;
  readonly #healthPollIntervalMs: number;
  readonly #healthPollTimeoutMs: number;
  readonly #onRuntimeLost: (detail: Vrm3dRuntimeLostDetail) => void;
  readonly #knownOwners = new Set<string>();
  #activeOwner: string | null = null;
  #activeModelId: string | null = null;
  #activeRuntimeGeneration: number | null = null;
  #healthGeneration = 0;
  #healthTimer: ReturnType<typeof setTimeout> | null = null;
  #consecutiveHealthErrors = 0;
  #healthRequest: Readonly<{
    generation: number;
    promise: Promise<Vrm3dRuntimeStatus>;
  }> | null = null;

  constructor(
    host: Vrm3dRendererHostPort,
    options: Vrm3dRendererAdapterOptions,
  ) {
    this.#host = host;
    this.#healthPollIntervalMs = boundedHealthDelay(
      options.healthPollIntervalMs,
      HEALTH_POLL_INTERVAL_MS,
    );
    this.#healthPollTimeoutMs = boundedHealthDelay(
      options.healthPollTimeoutMs,
      HEALTH_POLL_TIMEOUT_MS,
    );
    this.#onRuntimeLost =
      options.onRuntimeLost ??
      ((detail) => {
        if (typeof window === "undefined") return;
        window.dispatchEvent(
          new CustomEvent(VRM3D_RUNTIME_LOST_EVENT, { detail }),
        );
      });
  }

  readonly adapter: AiAvatarRuntimeAdapter<AiAvatarCommitPayload> = {
    mode: "vrm3d",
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
    const sessionOwner = `vrm3d:${context.generation}`;
    const request = runtimeRequest(payload, sessionOwner);
    this.#knownOwners.add(sessionOwner);
    const abortStop = () => {
      void this.#host.forceStop(sessionOwner).catch(() => undefined);
    };
    context.operationSignal.addEventListener("abort", abortStop, {
      once: true,
    });
    try {
      const result = await waitWithAbort(
        this.#host.start(request),
        context.operationSignal,
      );
      if (!context.isCurrent()) {
        await this.#host.forceStop(sessionOwner);
        throw new Error("ai_avatar.vrm3d_runtime_superseded");
      }
      this.#activeOwner = sessionOwner;
      this.#activeModelId = result.modelId;
      this.#activeRuntimeGeneration = context.generation;
      registerVerifiedVrm3dControlProfile({
        sessionOwner,
        modelId: result.modelId,
        fixedMouthExpression: result.fixedMouthExpression,
      });
      this.#startHealthMonitor(sessionOwner);
    } catch (error) {
      clearVerifiedVrm3dControlProfile(sessionOwner);
      await this.#host.forceStop(sessionOwner).catch(() => undefined);
      throw error;
    } finally {
      context.operationSignal.removeEventListener("abort", abortStop);
      this.#knownOwners.delete(sessionOwner);
    }
  }

  async update(
    payload: AiAvatarCommitPayload,
    context: AiAvatarRuntimeOperationContext,
  ): Promise<void> {
    throwIfAborted(context.operationSignal);
    if (
      this.#activeOwner === null ||
      this.#activeModelId !== payload.settings.modeSettings.vrm3d.modelId
    ) {
      throw new Error("ai_avatar.vrm3d_session_not_ready");
    }
    const status = await waitWithAbort(
      this.#host.status(),
      context.operationSignal,
    );
    if (
      !status.active ||
      !status.ready ||
      status.sessionOwner !== this.#activeOwner
    ) {
      clearVerifiedVrm3dControlProfile(this.#activeOwner);
      throw new Error("ai_avatar.vrm3d_session_not_ready");
    }
  }

  async stop(context: AiAvatarRuntimeOperationContext): Promise<void> {
    throwIfAborted(context.operationSignal);
    const owner = this.#activeOwner;
    if (owner === null) return;
    this.#stopHealthMonitor();
    const result = await waitWithAbort(
      this.#host.stop(owner),
      context.operationSignal,
    );
    if (!result.stopped) throw new Error("ai_avatar.vrm3d_stop_failed");
    this.#clearActive(owner);
  }

  async release(context: AiAvatarRuntimeOperationContext): Promise<void> {
    throwIfAborted(context.operationSignal);
    const owner = this.#activeOwner;
    this.#stopHealthMonitor();
    if (owner !== null) this.#clearActive(owner);
  }

  async forceStop(context: AiAvatarRuntimeOperationContext): Promise<void> {
    this.#stopHealthMonitor();
    const owners = new Set(this.#knownOwners);
    if (this.#activeOwner !== null) owners.add(this.#activeOwner);
    for (const owner of owners) clearVerifiedVrm3dControlProfile(owner);
    this.#activeOwner = null;
    this.#activeModelId = null;
    this.#activeRuntimeGeneration = null;
    const [stopResults, bubbleResult] = await waitWithAbort(
      Promise.all([
        Promise.allSettled(
          [...owners].map((owner) => this.#host.forceStop(owner)),
        ),
        Promise.allSettled([this.#host.closeBubbles()]).then(
          (results) => results[0],
        ),
      ]),
      context.operationSignal,
    );
    if (
      bubbleResult?.status === "rejected" ||
      stopResults.some(
        (result) =>
          result.status === "rejected" ||
          (result.status === "fulfilled" && !result.value.stopped),
      )
    ) {
      throw new Error("ai_avatar.vrm3d_force_stop_failed");
    }
  }

  async action(action: Vrm3dFixedAction): Promise<void> {
    const owner = this.#activeOwner;
    if (owner === null) throw new Error("ai_avatar.vrm3d_session_not_ready");
    try {
      await this.#host.action(owner, action);
    } catch (error) {
      clearVerifiedVrm3dControlProfile(owner);
      throw error;
    }
  }

  async mouth(open: boolean): Promise<void> {
    const owner = this.#activeOwner;
    if (owner === null) throw new Error("ai_avatar.vrm3d_session_not_ready");
    try {
      await this.#host.mouth(owner, open);
    } catch (error) {
      clearVerifiedVrm3dControlProfile(owner);
      throw error;
    }
  }

  #clearActive(owner: string): void {
    clearVerifiedVrm3dControlProfile(owner);
    if (this.#activeOwner === owner) {
      this.#activeOwner = null;
      this.#activeModelId = null;
      this.#activeRuntimeGeneration = null;
    }
  }

  #startHealthMonitor(owner: string): void {
    this.#stopHealthMonitor();
    const generation = this.#healthGeneration;
    const schedule = () => {
      if (
        generation !== this.#healthGeneration ||
        this.#activeOwner !== owner
      ) {
        return;
      }
      this.#healthTimer = setTimeout(() => {
        this.#healthTimer = null;
        void this.#pollHealth(owner, generation).finally(schedule);
      }, this.#healthPollIntervalMs);
    };
    schedule();
  }

  #stopHealthMonitor(): void {
    this.#healthGeneration += 1;
    this.#consecutiveHealthErrors = 0;
    if (this.#healthTimer !== null) {
      clearTimeout(this.#healthTimer);
      this.#healthTimer = null;
    }
  }

  async #pollHealth(owner: string, generation: number): Promise<void> {
    if (generation !== this.#healthGeneration || this.#activeOwner !== owner) {
      return;
    }
    let lost = false;
    try {
      const existing = this.#healthRequest;
      if (existing !== null && existing.generation !== generation) {
        await withTimeout(existing.promise, this.#healthPollTimeoutMs).catch(
          () => undefined,
        );
        return;
      }
      const request = existing?.promise ?? this.#host.status();
      const tracked = existing ?? { generation, promise: request };
      this.#healthRequest = tracked;
      void request.then(
        () => {
          if (this.#healthRequest === tracked) this.#healthRequest = null;
        },
        () => {
          if (this.#healthRequest === tracked) this.#healthRequest = null;
        },
      );
      const status = await withTimeout(request, this.#healthPollTimeoutMs);
      this.#consecutiveHealthErrors = 0;
      lost =
        !status.active ||
        !status.ready ||
        status.sessionOwner !== owner ||
        status.modelId !== this.#activeModelId;
    } catch {
      this.#consecutiveHealthErrors += 1;
      lost = this.#consecutiveHealthErrors >= 2;
    }
    if (
      !lost ||
      generation !== this.#healthGeneration ||
      this.#activeOwner !== owner
    ) {
      return;
    }
    const modelId = this.#activeModelId;
    const runtimeGeneration = this.#activeRuntimeGeneration;
    this.#stopHealthMonitor();
    this.#clearActive(owner);
    this.#onRuntimeLost({
      generation: runtimeGeneration ?? -1,
      sessionOwner: owner,
      modelId,
    });
    void this.#host.forceStop(owner).catch(() => undefined);
  }
}

export function createVrm3dRendererAdapter(
  host: Vrm3dRendererHostPort = DEFAULT_HOST_PORT,
  options: Vrm3dRendererAdapterOptions = {},
): AiAvatarRuntimeAdapter<AiAvatarCommitPayload> {
  const controller = new Vrm3dRendererAdapterController(host, options);
  currentController = controller;
  return controller.adapter;
}

export async function publishActiveVrm3dAction(
  action: Vrm3dFixedAction,
): Promise<void> {
  const controller = currentController;
  if (controller === null) {
    throw new Error("ai_avatar.vrm3d_session_not_ready");
  }
  await controller.action(action);
}

export async function setActiveVrm3dMouth(open: boolean): Promise<void> {
  const controller = currentController;
  if (controller === null) {
    throw new Error("ai_avatar.vrm3d_session_not_ready");
  }
  await controller.mouth(open);
}

async function withTimeout<T>(
  promise: Promise<T>,
  timeoutMs: number,
): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | null = null;
  try {
    return await Promise.race([
      promise,
      new Promise<never>((_, reject) => {
        timer = setTimeout(
          () => reject(new Error("ai_avatar.vrm3d_health_timeout")),
          timeoutMs,
        );
      }),
    ]);
  } finally {
    if (timer !== null) clearTimeout(timer);
  }
}
