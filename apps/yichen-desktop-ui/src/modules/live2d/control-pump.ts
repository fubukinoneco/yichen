import type { Live2dControl } from "./contracts.js";

export type Live2dControlPumpResult =
  | "published"
  | "superseded"
  | "dropped"
  | "stale";

export type Live2dControlPumpSnapshot = Readonly<{
  epoch: number;
  inFlight: 0 | 1;
  pending: 0 | 1;
  timedOut: boolean;
}>;

type PendingControl = {
  control: Live2dControl;
  epoch: number;
  resolve: (result: Live2dControlPumpResult) => void;
  reject: (error: Error) => void;
};

type Live2dControlPumpOptions = Readonly<{
  publish: (control: Live2dControl, epoch: number) => Promise<void>;
  timeoutMs?: number;
  hardHangTimeoutMs?: number;
  onHardHang?: (control: Live2dControl, epoch: number) => void;
  schedule?: (
    callback: () => void,
    delayMs: number,
  ) => ReturnType<typeof setTimeout>;
  cancel?: (timer: ReturnType<typeof setTimeout>) => void;
}>;

const DEFAULT_CONTROL_TIMEOUT_MS = 750;
const DEFAULT_HARD_HANG_TIMEOUT_MS = 5_000;

function normalizedTimeout(value: number | undefined): number {
  return Number.isFinite(value)
    ? Math.max(10, Math.min(10_000, Math.round(value ?? 0)))
    : DEFAULT_CONTROL_TIMEOUT_MS;
}

function normalizedHardHangTimeout(
  value: number | undefined,
  timeoutMs: number,
): number {
  const requested = Number.isFinite(value)
    ? Math.round(value ?? DEFAULT_HARD_HANG_TIMEOUT_MS)
    : DEFAULT_HARD_HANG_TIMEOUT_MS;
  return Math.max(timeoutMs + 10, Math.min(60_000, requested));
}

function isCriticalControl(control: Live2dControl): boolean {
  return (
    control.kind === "motion" ||
    control.kind === "cue" ||
    control.kind === "fixedMouth"
  );
}

/**
 * A bounded IPC pump: one actual publisher call plus one latest pending item.
 * A timed-out underlying invoke remains the sole in-flight call until it
 * really settles, so a permanently hung native IPC cannot accumulate calls.
 */
export class Live2dControlPump {
  readonly #publish: Live2dControlPumpOptions["publish"];
  readonly #timeoutMs: number;
  readonly #hardHangTimeoutMs: number;
  readonly #onHardHang: NonNullable<Live2dControlPumpOptions["onHardHang"]>;
  readonly #schedule: NonNullable<Live2dControlPumpOptions["schedule"]>;
  readonly #cancel: NonNullable<Live2dControlPumpOptions["cancel"]>;
  #epoch = 0;
  #inFlight: PendingControl | null = null;
  #pending: PendingControl | null = null;
  #timedOut = false;

  constructor(options: Live2dControlPumpOptions) {
    this.#publish = options.publish;
    this.#timeoutMs = normalizedTimeout(options.timeoutMs);
    this.#hardHangTimeoutMs = normalizedHardHangTimeout(
      options.hardHangTimeoutMs,
      this.#timeoutMs,
    );
    this.#onHardHang = options.onHardHang ?? (() => undefined);
    // Browser timer functions require the Window receiver. Keep the injected
    // hooks untouched, but wrap native timers instead of storing them unbound.
    this.#schedule =
      options.schedule ??
      ((callback, delayMs) => globalThis.setTimeout(callback, delayMs));
    this.#cancel =
      options.cancel ?? ((timer) => globalThis.clearTimeout(timer));
  }

  reset(epoch: number): void {
    if (!Number.isSafeInteger(epoch) || epoch < 0) {
      throw new Error("live2d.control_epoch_invalid");
    }
    this.#epoch = epoch;
    const pending = this.#pending;
    this.#pending = null;
    pending?.resolve("stale");
  }

  enqueue(
    control: Live2dControl,
    epoch = this.#epoch,
  ): Promise<Live2dControlPumpResult> {
    if (epoch !== this.#epoch) return Promise.resolve("stale");
    if (this.#timedOut) {
      return Promise.reject(new Error("live2d.control_channel_blocked"));
    }
    return new Promise<Live2dControlPumpResult>((resolve, reject) => {
      const entry: PendingControl = {
        control,
        epoch,
        resolve,
        reject,
      };
      if (this.#inFlight === null) {
        this.#start(entry);
        return;
      }
      const pending = this.#pending;
      if (
        pending !== null &&
        isCriticalControl(pending.control) &&
        !isCriticalControl(control)
      ) {
        resolve("dropped");
        return;
      }
      if (pending !== null) pending.resolve("superseded");
      this.#pending = entry;
    });
  }

  snapshot(): Live2dControlPumpSnapshot {
    return {
      epoch: this.#epoch,
      inFlight: this.#inFlight === null ? 0 : 1,
      pending: this.#pending === null ? 0 : 1,
      timedOut: this.#timedOut,
    };
  }

  #start(entry: PendingControl): void {
    if (entry.epoch !== this.#epoch) {
      entry.resolve("stale");
      return;
    }
    this.#inFlight = entry;
    let callerSettled = false;
    const timer = this.#schedule(() => {
      if (this.#inFlight !== entry) return;
      callerSettled = true;
      this.#timedOut = true;
      entry.reject(new Error("live2d.control_publish_timeout"));
      const pending = this.#pending;
      this.#pending = null;
      pending?.reject(new Error("live2d.control_channel_blocked"));
    }, this.#timeoutMs);
    const hardHangTimer = this.#schedule(() => {
      if (this.#inFlight !== entry || !this.#timedOut) return;
      try {
        this.#onHardHang(entry.control, entry.epoch);
      } catch {
        // A health escalation must not create another unhandled control task.
      }
    }, this.#hardHangTimeoutMs);

    const publishing = Promise.resolve().then(() =>
      this.#publish(entry.control, entry.epoch),
    );
    void publishing
      .then(
        () => {
          if (callerSettled) return;
          callerSettled = true;
          entry.resolve(entry.epoch === this.#epoch ? "published" : "stale");
        },
        (error: unknown) => {
          if (callerSettled) return;
          callerSettled = true;
          entry.reject(
            error instanceof Error
              ? error
              : new Error("live2d.control_publish_failed"),
          );
        },
      )
      .finally(() => {
        this.#cancel(timer);
        this.#cancel(hardHangTimer);
        if (this.#inFlight !== entry) return;
        this.#inFlight = null;
        this.#timedOut = false;
        const pending = this.#pending;
        this.#pending = null;
        if (pending !== null) this.#start(pending);
      });
  }
}
