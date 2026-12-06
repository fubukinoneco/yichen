import type {
  AiAvatarEffectiveMode,
  AiAvatarRuntimeSelection,
} from "./contracts.js";

type RendererMode = Exclude<AiAvatarEffectiveMode, "off">;

export type AiAvatarRuntimeRequest<TPayload> = Readonly<{
  runtime: AiAvatarRuntimeSelection;
  /**
   * Stable identity for the selected model plus renderer-affecting settings.
   * A changed revision always tears down the old renderer before starting the
   * replacement, even when mode and backend are unchanged.
   */
  rendererRevision: string;
  payload: TPayload;
}>;

export type AiAvatarRuntimeOperationContext = Readonly<{
  generation: number;
  runtime: AiAvatarRuntimeSelection;
  lifetimeSignal: AbortSignal;
  operationSignal: AbortSignal;
  isCurrent: () => boolean;
}>;

export type AiAvatarRuntimeAdapter<TPayload> = Readonly<{
  mode: RendererMode;
  /**
   * Hooks must yield immediately and keep heavy decoding/rendering outside the
   * UI thread. Start/update must honor operationSignal and check isCurrent()
   * again before publishing a window, process, model, or texture handle. A
   * late local candidate must be destroyed inside the adapter instead.
   */
  start: (
    payload: TPayload,
    context: AiAvatarRuntimeOperationContext,
  ) => Promise<void>;
  update: (
    payload: TPayload,
    context: AiAvatarRuntimeOperationContext,
  ) => Promise<void>;
  /**
   * Cleanup runs after lifetimeSignal is already aborted. It must therefore
   * honor operationSignal, not isCurrent(), and remain safe to retry.
   */
  stop: (context: AiAvatarRuntimeOperationContext) => Promise<void>;
  release: (context: AiAvatarRuntimeOperationContext) => Promise<void>;
  /**
   * Required, idempotent emergency path. A sidecar adapter must kill its
   * process; an in-process adapter must close windows and destroy resources.
   */
  forceStop: (context: AiAvatarRuntimeOperationContext) => Promise<void>;
}>;

export type AiAvatarRuntimeCoordinatorOptions<TPayload> = Readonly<{
  adapters: Readonly<
    Partial<Record<RendererMode, AiAvatarRuntimeAdapter<TPayload>>>
  >;
  applySharedBubbles: (
    payload: TPayload,
    context: AiAvatarRuntimeOperationContext,
  ) => Promise<void>;
  /**
   * Independent emergency cleanup for partially applied or orphaned bubble
   * windows. Production hosts must provide a real, idempotent close operation.
   */
  forceCloseSharedBubbles: (
    payload: TPayload,
    context: AiAvatarRuntimeOperationContext,
  ) => Promise<void>;
  operationTimeoutMs?: number;
  startTimeoutMs?: number;
  forceStopTimeoutMs?: number;
  /**
   * Optional process-wide allocator for hosts whose surface identities must
   * remain unique across coordinator remounts. The default stays instance
   * local for isolated consumers and tests.
   */
  allocateGeneration?: () => number;
}>;

export type AiAvatarRuntimeTransitionResult = Readonly<{
  generation: number;
  runtime: AiAvatarRuntimeSelection;
  status: "applied" | "superseded" | "failed";
  forced: boolean;
  errors: readonly string[];
  /** Non-fatal reconciliation failures after the renderer is already safe. */
  warnings?: readonly string[];
}>;

export type AiAvatarRuntimeCoordinatorSnapshot = Readonly<{
  latestGeneration: number;
  phase:
    | "idle"
    | "transitioning"
    | "active"
    | "cleanup_failed"
    | "disposing"
    | "disposed";
  activeMode: AiAvatarEffectiveMode;
  activeBackend: "cpu" | "gpu" | null;
  activeRendererRevision: string | null;
  pendingTransitions: number;
  pendingBubbleCloseOperations: number;
  cleanupRequired: boolean;
  disposed: boolean;
}>;

type ActiveRenderer<TPayload> = {
  adapter: AiAvatarRuntimeAdapter<TPayload>;
  request: AiAvatarRuntimeRequest<TPayload>;
  lifetime: AbortController;
};

type QueuedTransition<TPayload> = {
  generation: number;
  request: AiAvatarRuntimeRequest<TPayload>;
  force: boolean;
  settled: boolean;
  resolve: (result: AiAvatarRuntimeTransitionResult) => void;
};

const OFF_RUNTIME: AiAvatarRuntimeSelection = {
  effectiveMode: "off",
  backend: null,
};
const OFF_RENDERER_REVISION = "off";

function normalizedTimeout(
  value: number | undefined,
  fallback: number,
): number {
  return Number.isFinite(value)
    ? Math.max(10, Math.min(60_000, Math.round(value ?? fallback)))
    : fallback;
}

function sameRenderer(
  left: AiAvatarRuntimeRequest<unknown>,
  right: AiAvatarRuntimeRequest<unknown>,
): boolean {
  return (
    left.runtime.effectiveMode === right.runtime.effectiveMode &&
    left.runtime.backend?.effectiveBackend ===
      right.runtime.backend?.effectiveBackend &&
    left.rendererRevision === right.rendererRevision
  );
}

function errorMessage(error: unknown): string {
  if (error instanceof Error && error.message !== "") return error.message;
  if (typeof error === "string" && error !== "") return error;
  return `ai_avatar.runtime_operation_failed:${String(error)}`;
}

export class AiAvatarRuntimeCoordinator<TPayload> {
  readonly #adapters: AiAvatarRuntimeCoordinatorOptions<TPayload>["adapters"];
  readonly #applySharedBubbles: AiAvatarRuntimeCoordinatorOptions<TPayload>["applySharedBubbles"];
  readonly #forceCloseSharedBubbles: (
    payload: TPayload,
    context: AiAvatarRuntimeOperationContext,
  ) => Promise<void>;
  readonly #operationTimeoutMs: number;
  readonly #startTimeoutMs: number;
  readonly #forceStopTimeoutMs: number;
  readonly #allocateGeneration: (() => number) | null;
  #active: ActiveRenderer<TPayload> | null = null;
  #inflightLifetime: AbortController | null = null;
  #currentOperation: Readonly<{
    name: string;
    controller: AbortController;
  }> | null = null;
  #latestGeneration = 0;
  #latestForceGeneration = 0;
  #pendingTransitions = 0;
  #cleanupRequired = false;
  #disposed = false;
  #disposePromise: Promise<AiAvatarRuntimeTransitionResult> | null = null;
  #disposeResult: AiAvatarRuntimeTransitionResult | null = null;
  #pendingForce: QueuedTransition<TPayload> | null = null;
  #pendingNormal: QueuedTransition<TPayload> | null = null;
  readonly #bubbleCloseTasks = new Set<Promise<void>>();
  #draining = false;

  constructor(options: AiAvatarRuntimeCoordinatorOptions<TPayload>) {
    this.#adapters = options.adapters;
    this.#applySharedBubbles = options.applySharedBubbles;
    this.#forceCloseSharedBubbles = options.forceCloseSharedBubbles;
    this.#operationTimeoutMs = normalizedTimeout(
      options.operationTimeoutMs,
      2_000,
    );
    this.#startTimeoutMs = normalizedTimeout(
      options.startTimeoutMs,
      this.#operationTimeoutMs,
    );
    this.#forceStopTimeoutMs = normalizedTimeout(
      options.forceStopTimeoutMs,
      750,
    );
    this.#allocateGeneration = options.allocateGeneration ?? null;
  }

  snapshot(): AiAvatarRuntimeCoordinatorSnapshot {
    const phase =
      this.#disposed && this.#pendingTransitions > 0
        ? "disposing"
        : this.#cleanupRequired
          ? "cleanup_failed"
          : this.#disposed
            ? "disposed"
            : this.#pendingTransitions > 0
              ? "transitioning"
              : this.#active === null
                ? "idle"
                : "active";
    return {
      latestGeneration: this.#latestGeneration,
      phase,
      activeMode: this.#active?.request.runtime.effectiveMode ?? "off",
      activeBackend:
        this.#active?.request.runtime.backend?.effectiveBackend ?? null,
      activeRendererRevision: this.#active?.request.rendererRevision ?? null,
      pendingTransitions: this.#pendingTransitions,
      pendingBubbleCloseOperations: this.#bubbleCloseTasks.size,
      cleanupRequired: this.#cleanupRequired,
      disposed: this.#disposed,
    };
  }

  apply(
    request: AiAvatarRuntimeRequest<TPayload>,
  ): Promise<AiAvatarRuntimeTransitionResult> {
    if (this.#disposed) {
      return Promise.resolve({
        generation: this.#latestGeneration,
        runtime: request.runtime,
        status: "failed",
        forced: false,
        errors: ["ai_avatar.runtime_coordinator_disposed"],
      });
    }
    return this.#enqueue(request, false);
  }

  forceDisable(payload: TPayload): Promise<AiAvatarRuntimeTransitionResult> {
    if (this.#disposed) return this.dispose(payload);
    this.#active?.lifetime.abort("ai_avatar.force_disabled");
    this.#inflightLifetime?.abort("ai_avatar.force_disabled");
    this.#interruptCurrentOperation("ai_avatar.force_disabled");
    return this.#enqueue(
      {
        runtime: OFF_RUNTIME,
        rendererRevision: OFF_RENDERER_REVISION,
        payload,
      },
      true,
    );
  }

  dispose(payload: TPayload): Promise<AiAvatarRuntimeTransitionResult> {
    if (this.#disposeResult !== null) {
      return Promise.resolve(this.#disposeResult);
    }
    if (this.#disposePromise !== null) return this.#disposePromise;
    this.#disposed = true;
    this.#active?.lifetime.abort("ai_avatar.coordinator_disposed");
    this.#inflightLifetime?.abort("ai_avatar.coordinator_disposed");
    this.#interruptCurrentOperation("ai_avatar.coordinator_disposed");
    const cleanup = this.#enqueue(
      {
        runtime: OFF_RUNTIME,
        rendererRevision: OFF_RENDERER_REVISION,
        payload,
      },
      true,
    )
      .then((result) => {
        if (
          result.status === "applied" &&
          this.#active === null &&
          !this.#cleanupRequired
        ) {
          this.#disposeResult = result;
        }
        return result;
      })
      .finally(() => {
        this.#disposePromise = null;
      });
    this.#disposePromise = cleanup;
    return cleanup;
  }

  #enqueue(
    request: AiAvatarRuntimeRequest<TPayload>,
    force: boolean,
  ): Promise<AiAvatarRuntimeTransitionResult> {
    const queuedRequest: AiAvatarRuntimeRequest<TPayload> = Object.freeze({
      runtime: Object.freeze({
        effectiveMode: request.runtime.effectiveMode,
        backend:
          request.runtime.backend === null
            ? null
            : Object.freeze({ ...request.runtime.backend }),
      }),
      rendererRevision: String(request.rendererRevision),
      payload: request.payload,
    });
    const generation =
      this.#allocateGeneration === null
        ? this.#latestGeneration + 1
        : this.#allocateGeneration();
    if (
      !Number.isSafeInteger(generation) ||
      generation <= this.#latestGeneration
    ) {
      return Promise.resolve({
        generation: this.#latestGeneration,
        runtime: request.runtime,
        status: "failed",
        forced: false,
        errors: ["ai_avatar.runtime_generation_invalid"],
      });
    }
    this.#latestGeneration = generation;
    if (force) this.#latestForceGeneration = generation;
    this.#inflightLifetime?.abort("ai_avatar.runtime_superseded");
    return new Promise<AiAvatarRuntimeTransitionResult>((resolve) => {
      const queued: QueuedTransition<TPayload> = {
        generation,
        request: queuedRequest,
        force,
        settled: false,
        resolve,
      };
      if (force) {
        if (this.#pendingForce !== null) {
          this.#settleSuperseded(this.#pendingForce);
        }
        if (this.#pendingNormal !== null) {
          this.#settleSuperseded(this.#pendingNormal);
          this.#pendingNormal = null;
        }
        this.#pendingForce = queued;
      } else {
        if (this.#pendingNormal !== null) {
          this.#settleSuperseded(this.#pendingNormal);
        }
        this.#pendingNormal = queued;
      }
      this.#pendingTransitions += 1;
      this.#scheduleDrain();
    });
  }

  #scheduleDrain(): void {
    if (this.#draining) return;
    this.#draining = true;
    queueMicrotask(() => {
      void this.#drain().catch(() => undefined);
    });
  }

  async #drain(): Promise<void> {
    try {
      while (true) {
        const queued = this.#takeNext();
        if (queued === null) return;
        let result: AiAvatarRuntimeTransitionResult;
        try {
          result = await this.#transition(
            queued.generation,
            queued.request,
            queued.force,
          );
        } catch (error) {
          result = {
            generation: queued.generation,
            runtime: queued.request.runtime,
            status: "failed",
            forced: false,
            errors: [errorMessage(error)],
          };
        }
        this.#settle(queued, result);
      }
    } finally {
      this.#draining = false;
      if (this.#pendingForce !== null || this.#pendingNormal !== null) {
        this.#scheduleDrain();
      }
    }
  }

  #takeNext(): QueuedTransition<TPayload> | null {
    if (this.#pendingForce !== null) {
      const queued = this.#pendingForce;
      this.#pendingForce = null;
      return queued;
    }
    if (this.#pendingNormal !== null) {
      const queued = this.#pendingNormal;
      this.#pendingNormal = null;
      return queued;
    }
    return null;
  }

  #settleSuperseded(queued: QueuedTransition<TPayload>): void {
    this.#settle(queued, {
      generation: queued.generation,
      runtime: queued.request.runtime,
      status: "superseded",
      forced: false,
      errors: [],
    });
  }

  #settle(
    queued: QueuedTransition<TPayload>,
    result: AiAvatarRuntimeTransitionResult,
  ): void {
    if (queued.settled) return;
    queued.settled = true;
    this.#pendingTransitions = Math.max(0, this.#pendingTransitions - 1);
    queued.resolve(result);
  }

  async #transition(
    generation: number,
    request: AiAvatarRuntimeRequest<TPayload>,
    force: boolean,
  ): Promise<AiAvatarRuntimeTransitionResult> {
    const errors: string[] = [];
    const warnings: string[] = [];
    let forced = false;
    if (this.#isSuperseded(generation, force)) {
      return {
        generation,
        runtime: request.runtime,
        status: "superseded",
        forced,
        errors,
      };
    }

    const previous = this.#active;
    const reusesRenderer =
      !force &&
      !this.#cleanupRequired &&
      previous !== null &&
      sameRenderer(previous.request, request);
    const requiresForcedCleanup = force || this.#cleanupRequired;

    if (requiresForcedCleanup || (!reusesRenderer && previous !== null)) {
      const shutdown = await this.#shutdownActive(
        generation,
        requiresForcedCleanup,
        errors,
      );
      forced ||= shutdown.forced;
      if (!shutdown.ok) {
        await this.#closeSharedBubbles(generation, request.payload, errors);
        forced = true;
        return {
          generation,
          runtime: request.runtime,
          status: "failed",
          forced,
          errors,
        };
      }
    }

    if (requiresForcedCleanup && request.runtime.effectiveMode !== "off") {
      const bubbleErrors: string[] = [];
      const bubblesClosed = await this.#closeSharedBubbles(
        generation,
        request.payload,
        bubbleErrors,
      );
      forced = true;
      if (!bubblesClosed) {
        errors.push(...bubbleErrors);
        return {
          generation,
          runtime: request.runtime,
          status: "failed",
          forced,
          errors,
        };
      }
      warnings.push(...bubbleErrors);
    }

    if (this.#isSuperseded(generation, force)) {
      return {
        generation,
        runtime: request.runtime,
        status: "superseded",
        forced,
        errors,
      };
    }

    const lifetime = reusesRenderer ? previous.lifetime : new AbortController();
    if (request.runtime.effectiveMode === "off") {
      this.#clearInflight(lifetime);
      const bubbleErrors: string[] = [];
      const bubblesClosed = await this.#closeSharedBubbles(
        generation,
        request.payload,
        bubbleErrors,
      );
      if (!bubblesClosed) errors.push(...bubbleErrors);
      else warnings.push(...bubbleErrors);
      return {
        generation,
        runtime: request.runtime,
        status: bubblesClosed ? "applied" : "failed",
        forced: true,
        errors,
        ...(warnings.length === 0 ? {} : { warnings }),
      };
    }
    if (!reusesRenderer && !force) {
      this.#inflightLifetime = lifetime;
    }
    try {
      await this.#withDeadline(
        "apply_shared_bubbles",
        this.#operationTimeoutMs,
        generation,
        request.runtime,
        lifetime,
        true,
        (context) => this.#applySharedBubbles(request.payload, context),
      );
    } catch (error) {
      const message = errorMessage(error);
      errors.push(message);
      let cleanupOk = true;
      if (reusesRenderer) {
        const shutdown = await this.#shutdownActive(
          generation,
          lifetime.signal.aborted,
          errors,
        );
        forced ||= shutdown.forced;
        cleanupOk = shutdown.ok;
      } else {
        lifetime.abort("ai_avatar.shared_bubbles_failed");
        this.#clearInflight(lifetime);
      }
      const bubblesClosed = await this.#closeSharedBubbles(
        generation,
        request.payload,
        errors,
      );
      forced = true;
      return {
        generation,
        runtime: request.runtime,
        status:
          cleanupOk && bubblesClosed && this.#isSuperseded(generation, force)
            ? "superseded"
            : "failed",
        forced,
        errors,
        ...(warnings.length === 0 ? {} : { warnings }),
      };
    }

    if (this.#isSuperseded(generation, force)) {
      if (!reusesRenderer) {
        lifetime.abort("ai_avatar.runtime_superseded");
        this.#clearInflight(lifetime);
      }
      const bubblesClosed = await this.#closeSharedBubbles(
        generation,
        request.payload,
        errors,
      );
      return {
        generation,
        runtime: request.runtime,
        status: bubblesClosed ? "superseded" : "failed",
        forced: true,
        errors,
      };
    }

    if (reusesRenderer && previous !== null) {
      try {
        await this.#withDeadline(
          "update_renderer",
          this.#operationTimeoutMs,
          generation,
          request.runtime,
          lifetime,
          true,
          (context) => previous.adapter.update(request.payload, context),
        );
        previous.request = request;
      } catch (error) {
        errors.push(errorMessage(error));
        const shutdown = await this.#shutdownActive(
          generation,
          lifetime.signal.aborted,
          errors,
        );
        forced ||= shutdown.forced;
        const bubblesClosed = await this.#closeSharedBubbles(
          generation,
          request.payload,
          errors,
        );
        forced = true;
        return {
          generation,
          runtime: request.runtime,
          status:
            shutdown.ok &&
            bubblesClosed &&
            this.#isSuperseded(generation, force)
              ? "superseded"
              : "failed",
          forced,
          errors,
        };
      }
      return {
        generation,
        runtime: request.runtime,
        status:
          generation === this.#latestGeneration ? "applied" : "superseded",
        forced,
        errors,
      };
    }

    const adapter = this.#adapters[request.runtime.effectiveMode];
    if (adapter === undefined) {
      lifetime.abort("ai_avatar.renderer_unavailable");
      this.#clearInflight(lifetime);
      await this.#closeSharedBubbles(generation, request.payload, errors);
      return {
        generation,
        runtime: request.runtime,
        status: "failed",
        forced: true,
        errors: [
          ...errors,
          `ai_avatar.renderer_unavailable:${request.runtime.effectiveMode}`,
        ],
      };
    }
    if (adapter.mode !== request.runtime.effectiveMode) {
      lifetime.abort("ai_avatar.renderer_adapter_mismatch");
      this.#clearInflight(lifetime);
      await this.#closeSharedBubbles(generation, request.payload, errors);
      return {
        generation,
        runtime: request.runtime,
        status: "failed",
        forced: true,
        errors: [
          ...errors,
          `ai_avatar.renderer_adapter_mismatch:${request.runtime.effectiveMode}:${adapter.mode}`,
        ],
      };
    }

    const candidate: ActiveRenderer<TPayload> = {
      adapter,
      request,
      lifetime,
    };
    this.#inflightLifetime = lifetime;
    try {
      await this.#withDeadline(
        "start_renderer",
        this.#startTimeoutMs,
        generation,
        request.runtime,
        lifetime,
        true,
        (context) => adapter.start(request.payload, context),
      );
    } catch (error) {
      errors.push(errorMessage(error));
      lifetime.abort("ai_avatar.renderer_start_failed");
      const stopped = await this.#forceStop(candidate, generation, errors);
      forced = true;
      this.#clearInflight(lifetime);
      if (!stopped) {
        this.#active = candidate;
        this.#cleanupRequired = true;
      }
      const bubblesClosed = await this.#closeSharedBubbles(
        generation,
        request.payload,
        errors,
      );
      return {
        generation,
        runtime: request.runtime,
        status:
          stopped && bubblesClosed && generation !== this.#latestGeneration
            ? "superseded"
            : "failed",
        forced,
        errors:
          stopped && bubblesClosed
            ? errors
            : [
                ...errors,
                ...(stopped ? [] : ["ai_avatar.force_stop_failed"]),
                ...(bubblesClosed
                  ? []
                  : ["ai_avatar.shared_bubbles_force_close_failed"]),
              ],
      };
    }
    this.#clearInflight(lifetime);

    if (generation !== this.#latestGeneration || lifetime.signal.aborted) {
      lifetime.abort("ai_avatar.runtime_superseded");
      const stopped = await this.#forceStop(candidate, generation, errors);
      if (!stopped) {
        this.#active = candidate;
        this.#cleanupRequired = true;
      }
      const bubblesClosed = await this.#closeSharedBubbles(
        generation,
        request.payload,
        errors,
      );
      return {
        generation,
        runtime: request.runtime,
        status: stopped && bubblesClosed ? "superseded" : "failed",
        forced: true,
        errors:
          stopped && bubblesClosed
            ? errors
            : [
                ...errors,
                ...(stopped ? [] : ["ai_avatar.force_stop_failed"]),
                ...(bubblesClosed
                  ? []
                  : ["ai_avatar.shared_bubbles_force_close_failed"]),
              ],
      };
    }

    this.#active = candidate;
    this.#cleanupRequired = false;
    return {
      generation,
      runtime: request.runtime,
      status: "applied",
      forced,
      errors,
      ...(warnings.length === 0 ? {} : { warnings }),
    };
  }

  async #shutdownActive(
    generation: number,
    force: boolean,
    errors: string[],
  ): Promise<Readonly<{ ok: boolean; forced: boolean }>> {
    const active = this.#active;
    if (active === null) return { ok: true, forced: false };
    active.lifetime.abort(
      force ? "ai_avatar.force_disabled" : "ai_avatar.runtime_replaced",
    );

    if (force) {
      const ok = await this.#forceStop(active, generation, errors);
      if (ok) {
        this.#active = null;
        this.#cleanupRequired = false;
      } else {
        this.#cleanupRequired = true;
      }
      return { ok, forced: true };
    }

    try {
      await this.#withDeadline(
        "stop_previous_renderer",
        this.#operationTimeoutMs,
        generation,
        active.request.runtime,
        active.lifetime,
        false,
        (context) => active.adapter.stop(context),
      );
      await this.#withDeadline(
        "release_previous_model",
        this.#operationTimeoutMs,
        generation,
        active.request.runtime,
        active.lifetime,
        false,
        (context) => active.adapter.release(context),
      );
      this.#active = null;
      this.#cleanupRequired = false;
      return { ok: true, forced: false };
    } catch (error) {
      errors.push(errorMessage(error));
      const ok = await this.#forceStop(active, generation, errors);
      if (ok) {
        this.#active = null;
        this.#cleanupRequired = false;
      } else {
        this.#cleanupRequired = true;
      }
      return { ok, forced: true };
    }
  }

  async #forceStop(
    active: ActiveRenderer<TPayload>,
    generation: number,
    errors: string[],
  ): Promise<boolean> {
    try {
      await this.#withDeadline(
        "force_stop_renderer",
        this.#forceStopTimeoutMs,
        generation,
        active.request.runtime,
        active.lifetime,
        false,
        (context) => active.adapter.forceStop(context),
      );
      return true;
    } catch (error) {
      errors.push(errorMessage(error));
      return false;
    }
  }

  async #closeSharedBubbles(
    generation: number,
    payload: TPayload,
    errors: string[],
  ): Promise<boolean> {
    for (let attempt = 0; attempt < 2; attempt += 1) {
      const lifetime = new AbortController();
      try {
        await this.#withDeadline(
          "force_close_shared_bubbles",
          this.#operationTimeoutMs,
          generation,
          OFF_RUNTIME,
          lifetime,
          false,
          (context) => this.#invokeTrackedBubbleClose(payload, context),
        );
        lifetime.abort("ai_avatar.shared_bubbles_closed");
        if (this.#active === null) this.#cleanupRequired = false;
        return true;
      } catch (error) {
        lifetime.abort("ai_avatar.shared_bubbles_close_failed");
        errors.push(errorMessage(error));
      }
    }
    this.#cleanupRequired = true;
    return false;
  }

  #invokeTrackedBubbleClose(
    payload: TPayload,
    context: AiAvatarRuntimeOperationContext,
  ): Promise<void> {
    if (this.#bubbleCloseTasks.size >= 2) {
      return Promise.reject(
        new Error("ai_avatar.shared_bubbles_close_channel_blocked"),
      );
    }
    let tracked: Promise<void>;
    tracked = Promise.resolve()
      .then(() => this.#forceCloseSharedBubbles(payload, context))
      .finally(() => {
        this.#bubbleCloseTasks.delete(tracked);
      });
    this.#bubbleCloseTasks.add(tracked);
    return tracked;
  }

  async #withDeadline(
    operation: string,
    timeoutMs: number,
    generation: number,
    runtime: AiAvatarRuntimeSelection,
    lifetime: AbortController,
    cancelOnLifetimeAbort: boolean,
    run: (context: AiAvatarRuntimeOperationContext) => Promise<void>,
  ): Promise<void> {
    const operationController = new AbortController();
    const currentOperation = {
      name: operation,
      controller: operationController,
    };
    this.#currentOperation = currentOperation;
    const abortOperation = () =>
      operationController.abort(lifetime.signal.reason);
    let rejectCancellation: ((reason: Error) => void) | null = null;
    const cancellation = new Promise<never>((_, reject) => {
      rejectCancellation = reject;
    });
    const rejectAbortedOperation = () => {
      const reason = operationController.signal.reason;
      rejectCancellation?.(
        reason instanceof Error
          ? reason
          : new Error(
              typeof reason === "string" && reason !== ""
                ? `ai_avatar.runtime_aborted:${reason}`
                : `ai_avatar.runtime_aborted:${operation}`,
            ),
      );
    };
    operationController.signal.addEventListener(
      "abort",
      rejectAbortedOperation,
      { once: true },
    );
    if (cancelOnLifetimeAbort) {
      if (lifetime.signal.aborted) abortOperation();
      else
        lifetime.signal.addEventListener("abort", abortOperation, {
          once: true,
        });
    }

    let timer: ReturnType<typeof setTimeout> | null = null;
    timer = setTimeout(() => {
      operationController.abort(
        new Error(`ai_avatar.runtime_timeout:${operation}`),
      );
    }, timeoutMs);
    const context: AiAvatarRuntimeOperationContext = {
      generation,
      runtime,
      lifetimeSignal: lifetime.signal,
      operationSignal: operationController.signal,
      isCurrent: () =>
        generation === this.#latestGeneration &&
        !this.#disposed &&
        !lifetime.signal.aborted,
    };
    try {
      await Promise.race([
        Promise.resolve().then(() => run(context)),
        cancellation,
      ]);
    } finally {
      if (timer !== null) clearTimeout(timer);
      if (this.#currentOperation === currentOperation) {
        this.#currentOperation = null;
      }
      operationController.signal.removeEventListener(
        "abort",
        rejectAbortedOperation,
      );
      if (cancelOnLifetimeAbort) {
        lifetime.signal.removeEventListener("abort", abortOperation);
      }
    }
  }

  #clearInflight(lifetime: AbortController): void {
    if (this.#inflightLifetime === lifetime) this.#inflightLifetime = null;
  }

  #isSuperseded(generation: number, force: boolean): boolean {
    return force
      ? generation !== this.#latestForceGeneration
      : generation !== this.#latestGeneration;
  }

  #interruptCurrentOperation(reason: string): void {
    const operation = this.#currentOperation;
    if (
      operation !== null &&
      operation.name !== "force_stop_renderer" &&
      !operation.controller.signal.aborted
    ) {
      operation.controller.abort(new Error(reason));
    }
  }
}
