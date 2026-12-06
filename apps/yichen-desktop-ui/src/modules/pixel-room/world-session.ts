import type { PixelRoomActivityProjection } from "./contracts.js";
import type { WorldRoomMode } from "./world-ports.js";

export const WORLD_ACTIVITY_READ_INTERVAL_MS = 60_000;
export const WORLD_REQUEST_TIMEOUT_MS = 8_000;

export type WorldSessionClock = Readonly<{
  setTimeout(callback: () => void, delayMs: number): unknown;
  clearTimeout(handle: unknown): void;
}>;

export type WorldRoomSessionOptions = Readonly<{
  mode?: WorldRoomMode;
  ownerId?: string;
  visible?: boolean;
  activityReader?: (
    signal: AbortSignal,
  ) => Promise<PixelRoomActivityProjection | null>;
  clock?: WorldSessionClock;
}>;

export type WorldSessionResourceKind =
  | "lease"
  | "subscription"
  | "object_url"
  | "other";

export type WorldSessionRequestOptions<T> = Readonly<{
  timeoutMs?: number;
  optional?: boolean;
  /** Releases a result that arrived after its view stopped owning the request. */
  onDiscard?: (value: T) => void;
}>;

export type WorldRoomSessionSnapshot = Readonly<{
  mode: WorldRoomMode;
  ownerId: string | null;
  visible: boolean;
  disposed: boolean;
  staticOnly: boolean;
  activeTimers: number;
  activeRequests: number;
  optionalRequests: number;
  activeResources: number;
  activeLeases: number;
  activeSubscriptions: number;
  activeObjectUrls: number;
  requestAttempts: number;
  failures: number;
  timeouts: number;
  modelRequests: 0;
}>;

export class WorldRoomUnavailableError extends Error {
  readonly code = "pixel_room.host_unavailable";

  constructor(capability: string) {
    super(`The pixel room host has not supplied ${capability}.`);
    this.name = "WorldRoomUnavailableError";
  }
}

export class WorldRoomRequestTimeoutError extends Error {
  readonly code = "pixel_room.request_timeout";

  constructor() {
    super("The pixel room request exceeded its bounded waiting time.");
    this.name = "WorldRoomRequestTimeoutError";
  }
}

type TimerRecord = { cancel: () => void };
type ResourceRecord = { kind: WorldSessionResourceKind; release: () => void };
type RequestRecord = {
  promise: Promise<unknown>;
  optional: boolean;
  cancel: () => void;
};
type ActivitySubscription = {
  token: symbol;
  onActivity: (activity: PixelRoomActivityProjection | null) => void;
  intervalMs: number;
  adaptive: boolean;
  idleSamples: number;
};
const defaultClock: WorldSessionClock = {
  setTimeout: (callback, delayMs) => globalThis.setTimeout(callback, delayMs),
  clearTimeout: (handle) =>
    globalThis.clearTimeout(handle as ReturnType<typeof setTimeout>),
};

/** Owns only one temporary view. It never stops a host runtime or saves a document. */
export class WorldRoomSession {
  readonly #options: WorldRoomSessionOptions;
  readonly #clock: WorldSessionClock;
  readonly #timers = new Map<string, TimerRecord>();
  readonly #requests = new Map<string, RequestRecord>();
  readonly #resources = new Map<symbol, ResourceRecord>();
  #visible: boolean;
  #disposed = false;
  #staticOnly = false;
  #generation = 0;
  #requestSerial = 0;
  #requestAttempts = 0;
  #failures = 0;
  #timeouts = 0;
  #consecutiveTimeouts = 0;
  #activitySubscription: ActivitySubscription | null = null;

  constructor(options: WorldRoomSessionOptions = {}) {
    this.#options = options;
    this.#clock = options.clock ?? defaultClock;
    this.#visible = options.visible ?? true;
  }

  get visible(): boolean {
    return this.#visible && !this.#disposed;
  }

  get disposed(): boolean {
    return this.#disposed;
  }

  get staticOnly(): boolean {
    return this.#staticOnly;
  }

  registerResource(
    kind: WorldSessionResourceKind,
    cleanup: () => void,
  ): () => void {
    const token = Symbol(kind);
    let released = false;
    const release = () => {
      if (released) return;
      released = true;
      this.#resources.delete(token);
      try {
        cleanup();
      } catch {
        this.#failures += 1;
      }
    };
    if (!this.visible) {
      release();
      return release;
    }
    this.#resources.set(token, { kind, release });
    return release;
  }

  /** A one-shot timer. Callers may schedule another step only while motion exists. */
  schedule(
    key: string,
    delayMs: number,
    callback: () => void | Promise<void>,
  ): () => void {
    this.#timers.get(key)?.cancel();
    if (!this.visible) return () => undefined;
    if (!Number.isFinite(delayMs) || delayMs < 0) {
      throw new RangeError(
        "Pixel room timer delays must be finite and nonnegative.",
      );
    }
    const generation = this.#generation;
    let cancelled = false;
    let handle: unknown;
    const record: TimerRecord = {
      cancel: () => {
        if (cancelled) return;
        cancelled = true;
        this.#clock.clearTimeout(handle);
        if (this.#timers.get(key) === record) this.#timers.delete(key);
      },
    };
    this.#timers.set(key, record);
    try {
      handle = this.#clock.setTimeout(() => {
        if (cancelled) return;
        cancelled = true;
        if (this.#timers.get(key) === record) this.#timers.delete(key);
        if (!this.visible || generation !== this.#generation) return;
        try {
          const result = callback();
          if (result !== undefined) {
            void result.catch(() => {
              this.#failures += 1;
            });
          }
        } catch {
          this.#failures += 1;
        }
      }, delayMs);
    } catch (error) {
      this.#timers.delete(key);
      throw error;
    }
    return record.cancel;
  }

  /** Single-flight per key; optional image/activity work shares one in-flight slot. */
  request<T>(
    key: string,
    task: (signal: AbortSignal) => Promise<T>,
    options: WorldSessionRequestOptions<T> = {},
  ): Promise<T | undefined> {
    if (!this.visible || (options.optional === true && this.#staticOnly)) {
      return Promise.resolve(undefined);
    }
    const existing = this.#requests.get(key);
    if (existing !== undefined)
      return existing.promise as Promise<T | undefined>;
    if (
      options.optional === true &&
      [...this.#requests.values()].some((request) => request.optional)
    ) {
      return Promise.resolve(undefined);
    }
    const timeoutMs = options.timeoutMs ?? WORLD_REQUEST_TIMEOUT_MS;
    if (!Number.isFinite(timeoutMs) || timeoutMs <= 0) {
      return Promise.reject(
        new RangeError(
          "Pixel room request timeouts must be finite and positive.",
        ),
      );
    }

    const generation = this.#generation;
    const controller = new AbortController();
    const serial = ++this.#requestSerial;
    this.#requestAttempts += 1;
    let settled = false;
    let cancelDeadline: () => void = () => undefined;
    let resolveResult!: (value: T | undefined) => void;
    let rejectResult!: (error: unknown) => void;
    const promise = new Promise<T | undefined>((resolve, reject) => {
      resolveResult = resolve;
      rejectResult = reject;
    });
    const finish = (value: T | undefined, error?: unknown) => {
      if (settled) return;
      settled = true;
      cancelDeadline();
      if (this.#requests.get(key) === record) this.#requests.delete(key);
      if (error === undefined) resolveResult(value);
      else rejectResult(error);
    };
    const record: RequestRecord = {
      promise,
      optional: options.optional === true,
      cancel: () => {
        finish(undefined);
        controller.abort();
      },
    };
    this.#requests.set(key, record);
    cancelDeadline = this.schedule(
      `request-deadline:${serial}`,
      timeoutMs,
      () => {
        finish(undefined, new WorldRoomRequestTimeoutError());
        controller.abort();
        this.#failures += 1;
        this.#timeouts += 1;
        this.#consecutiveTimeouts += 1;
        if (this.#consecutiveTimeouts >= 2) this.setStaticOnly(true);
      },
    );

    void Promise.resolve()
      .then(() => {
        if (controller.signal.aborted)
          throw new DOMException(
            "The pixel room request was cancelled.",
            "AbortError",
          );
        return task(controller.signal);
      })
      .then(
        (value) => {
          if (settled || !this.visible || generation !== this.#generation) {
            try {
              options.onDiscard?.(value);
            } catch {
              this.#failures += 1;
            }
            finish(undefined);
            return;
          }
          this.#consecutiveTimeouts = 0;
          finish(value);
        },
        (error: unknown) => {
          if (
            settled ||
            controller.signal.aborted ||
            !this.visible ||
            generation !== this.#generation
          ) {
            finish(undefined);
            return;
          }
          this.#failures += 1;
          finish(undefined, error);
        },
      );
    return promise;
  }

  cancelTimer(key: string): void {
    this.#timers.get(key)?.cancel();
  }

  cancelRequest(key: string): void {
    this.#requests.get(key)?.cancel();
  }

  startActivityPolling(
    onActivity: (activity: PixelRoomActivityProjection | null) => void,
    options: Readonly<{ intervalMs?: number }> = {},
  ): () => void {
    if (this.#options.activityReader === undefined)
      throw new WorldRoomUnavailableError("a read-only activity projection");
    const intervalMs = options.intervalMs ?? WORLD_ACTIVITY_READ_INTERVAL_MS;
    if (!Number.isFinite(intervalMs) || intervalMs < 1_000) {
      throw new RangeError(
        "The activity projection interval must be at least one second.",
      );
    }
    this.#stopActivityWork();
    const subscription: ActivitySubscription = {
      token: Symbol("activity"),
      onActivity,
      intervalMs,
      adaptive: options.intervalMs === undefined,
      idleSamples: 0,
    };
    this.#activitySubscription = subscription;
    this.#pollActivity(subscription);
    return () => {
      if (this.#activitySubscription?.token !== subscription.token) return;
      this.#activitySubscription = null;
      this.#stopActivityWork();
    };
  }

  /** Manual refresh can probe a stale projection once, without a retry loop. */
  refreshActivity(): Promise<PixelRoomActivityProjection | null | undefined> {
    const reader = this.#options.activityReader;
    if (reader === undefined)
      return Promise.reject(
        new WorldRoomUnavailableError("a read-only activity projection"),
      );
    return this.request("activity", reader);
  }

  wakeActivityPolling(): void {
    const subscription = this.#activitySubscription;
    if (!this.visible || this.#staticOnly || subscription === null) return;
    subscription.idleSamples = 0;
    this.schedule("activity-poll", subscription.intervalMs, () =>
      this.#pollActivity(subscription),
    );
  }

  setStaticOnly(enabled: boolean): void {
    if (this.#disposed || this.#staticOnly === enabled) return;
    this.#staticOnly = enabled;
    if (enabled) {
      this.#timers.get("activity-poll")?.cancel();
      for (const request of [...this.#requests.values()]) {
        if (request.optional) request.cancel();
      }
    } else {
      this.#consecutiveTimeouts = 0;
      if (this.#activitySubscription !== null)
        this.#pollActivity(this.#activitySubscription);
    }
  }

  setVisible(visible: boolean): void {
    if (this.#disposed || this.#visible === visible) return;
    this.#visible = visible;
    this.#generation += 1;
    if (!visible) {
      this.#releaseViewResources();
      return;
    }
    if (this.#activitySubscription !== null) {
      this.#activitySubscription.idleSamples = 0;
      this.#pollActivity(this.#activitySubscription);
    }
  }

  dispose(): void {
    if (this.#disposed) return;
    this.#disposed = true;
    this.#visible = false;
    this.#generation += 1;
    this.#activitySubscription = null;
    this.#releaseViewResources();
  }

  /** Counts existing work on demand; this method creates no observer or sampler. */
  snapshot(): WorldRoomSessionSnapshot {
    let leases = 0;
    let subscriptions = 0;
    let objectUrls = 0;
    for (const resource of this.#resources.values()) {
      if (resource.kind === "lease") leases += 1;
      if (resource.kind === "subscription") subscriptions += 1;
      if (resource.kind === "object_url") objectUrls += 1;
    }
    return {
      mode: this.#options.mode ?? "personal",
      ownerId: this.#options.ownerId ?? null,
      visible: this.visible,
      disposed: this.#disposed,
      staticOnly: this.#staticOnly,
      activeTimers: this.#timers.size,
      activeRequests: this.#requests.size,
      optionalRequests: [...this.#requests.values()].filter(
        (request) => request.optional,
      ).length,
      activeResources: this.#resources.size,
      activeLeases: leases,
      activeSubscriptions: subscriptions,
      activeObjectUrls: objectUrls,
      requestAttempts: this.#requestAttempts,
      failures: this.#failures,
      timeouts: this.#timeouts,
      modelRequests: 0,
    };
  }

  #pollActivity(subscription: ActivitySubscription): void {
    if (
      !this.visible ||
      this.#staticOnly ||
      this.#activitySubscription?.token !== subscription.token
    )
      return;
    const reader = this.#options.activityReader;
    if (reader === undefined) return;
    const generation = this.#generation;
    void this.request("activity", reader, { optional: true })
      .then((activity) => {
        if (
          activity !== undefined &&
          this.visible &&
          generation === this.#generation &&
          this.#activitySubscription?.token === subscription.token
        ) {
          subscription.idleSamples =
            activity?.beichen?.state === "idle"
              ? subscription.idleSamples + 1
              : 0;
          subscription.onActivity(activity);
        }
      })
      .catch(() => undefined)
      .finally(() => {
        if (
          !this.visible ||
          this.#staticOnly ||
          generation !== this.#generation ||
          this.#activitySubscription?.token !== subscription.token
        )
          return;
        const interval = subscription.adaptive
          ? ([60_000, 120_000, 180_000, 300_000][
              Math.min(3, Math.floor(subscription.idleSamples / 3))
            ] ?? 300_000)
          : subscription.intervalMs;
        this.schedule("activity-poll", interval, () =>
          this.#pollActivity(subscription),
        );
      });
  }

  #stopActivityWork(): void {
    this.#timers.get("activity-poll")?.cancel();
    this.cancelRequest("activity");
  }

  #releaseViewResources(): void {
    for (const request of [...this.#requests.values()]) request.cancel();
    for (const timer of [...this.#timers.values()]) timer.cancel();
    for (const resource of [...this.#resources.values()]) resource.release();
  }
}
