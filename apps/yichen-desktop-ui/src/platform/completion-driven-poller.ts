export type CompletionDrivenPollScheduler = Readonly<{
  setTimeout: (callback: () => void, delayMs: number) => unknown;
  clearTimeout: (timerId: unknown) => void;
}>;

export type CompletionDrivenPoller = Readonly<{
  start: (immediate?: boolean) => void;
  refresh: () => Promise<void>;
  stop: () => void;
}>;

const defaultCompletionDrivenPollScheduler: CompletionDrivenPollScheduler = {
  setTimeout: (callback, delayMs) => globalThis.setTimeout(callback, delayMs),
  clearTimeout: (timerId) =>
    globalThis.clearTimeout(
      timerId as ReturnType<typeof globalThis.setTimeout>,
    ),
};

export function createCompletionDrivenPoller(
  operation: () => Promise<void>,
  intervalMs: number,
  scheduler: CompletionDrivenPollScheduler = defaultCompletionDrivenPollScheduler,
  availability?: Readonly<{
    enabled: () => boolean;
    subscribe: (listener: () => void) => () => void;
  }>,
): CompletionDrivenPoller {
  let running = false;
  let timerId: unknown | null = null;
  let inFlight: Promise<void> | null = null;
  let unsubscribe: (() => void) | null = null;
  let refreshAfterCompletion = false;

  const clearScheduled = () => {
    if (timerId === null) return;
    scheduler.clearTimeout(timerId);
    timerId = null;
  };
  const schedule = () => {
    if (
      !running ||
      availability?.enabled() === false ||
      timerId !== null ||
      inFlight !== null
    )
      return;
    timerId = scheduler.setTimeout(() => {
      timerId = null;
      if (!running) return;
      void refresh().catch(() => undefined);
    }, intervalMs);
  };
  const refresh = (): Promise<void> => {
    if (inFlight !== null) return inFlight;
    clearScheduled();
    if (availability?.enabled() === false) return Promise.resolve();
    let tracked: Promise<void>;
    tracked = Promise.resolve()
      .then(() => (availability?.enabled() === false ? undefined : operation()))
      .finally(() => {
        if (inFlight !== tracked) return;
        inFlight = null;
        const refreshPending = refreshAfterCompletion;
        refreshAfterCompletion = false;
        if (refreshPending && running && availability?.enabled() !== false) {
          void refresh().catch(() => undefined);
        } else {
          schedule();
        }
      });
    inFlight = tracked;
    return tracked;
  };

  return {
    start(immediate = true) {
      if (running) return;
      running = true;
      unsubscribe =
        availability?.subscribe(() => {
          clearScheduled();
          refreshAfterCompletion = false;
          if (!running || !availability.enabled()) return;
          if (inFlight !== null) {
            // An explicit connection can complete while the previous session is still reading.
            refreshAfterCompletion = true;
          } else {
            void refresh().catch(() => undefined);
          }
        }) ?? null;
      if (immediate) {
        void refresh().catch(() => undefined);
      } else {
        schedule();
      }
    },
    refresh,
    stop() {
      running = false;
      refreshAfterCompletion = false;
      unsubscribe?.();
      unsubscribe = null;
      clearScheduled();
    },
  };
}
