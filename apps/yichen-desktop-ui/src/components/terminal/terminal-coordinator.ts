import {
  createDefaultTerminalSources,
  type TerminalSourceId,
  type TerminalSourceRegistry,
} from "./terminal-source-port.js";

const POLL_INTERVAL_MS = 3_000;

export type TerminalReadStatus = "idle" | "loading" | "ready" | "error";

export type TerminalViewSnapshot = Readonly<{
  sourceId: TerminalSourceId;
  lines: ReadonlyArray<string>;
  status: TerminalReadStatus;
  observedAtUnixMs: number | null;
}>;

export type TerminalScheduler = Readonly<{
  now: () => number;
  setTimeout: (callback: () => void, delayMs: number) => number;
  clearTimeout: (timerId: number) => void;
}>;

const defaultScheduler: TerminalScheduler = {
  now: () => Date.now(),
  setTimeout: (callback, delayMs) => window.setTimeout(callback, delayMs),
  clearTimeout: (timerId) => window.clearTimeout(timerId),
};

function initialSnapshot(sourceId: TerminalSourceId): TerminalViewSnapshot {
  return {
    sourceId,
    lines: [],
    status: "idle",
    observedAtUnixMs: null,
  };
}

export function createTerminalCoordinator(
  sources: TerminalSourceRegistry = createDefaultTerminalSources(),
  scheduler: TerminalScheduler = defaultScheduler,
) {
  let snapshot = initialSnapshot("llm_workbench");
  let subscriberCount = 0;
  let generation = 0;
  let timerId: number | null = null;
  let activeController: AbortController | null = null;
  let paused = false;
  const listeners = new Set<() => void>();

  const emit = () => {
    for (const listener of listeners) listener();
  };

  const clearTimer = () => {
    if (timerId === null) return;
    scheduler.clearTimeout(timerId);
    timerId = null;
  };

  const stopCurrentRead = () => {
    clearTimer();
    activeController?.abort();
    activeController = null;
  };

  const scheduleNext = () => {
    clearTimer();
    if (subscriberCount === 0 || paused) return;
    timerId = scheduler.setTimeout(() => {
      timerId = null;
      void readCurrentSource();
    }, POLL_INTERVAL_MS);
  };

  const readCurrentSource = async (): Promise<void> => {
    if (subscriberCount === 0 || activeController !== null || paused) return;
    const readGeneration = generation;
    const sourceId = snapshot.sourceId;
    const controller = new AbortController();
    activeController = controller;
    snapshot = { ...snapshot, status: "loading" };
    emit();
    try {
      const lines = await sources[sourceId].read(controller.signal);
      if (
        controller.signal.aborted ||
        subscriberCount === 0 ||
        generation !== readGeneration ||
        snapshot.sourceId !== sourceId
      ) {
        return;
      }
      snapshot = {
        sourceId,
        lines: [...lines],
        status: "ready",
        observedAtUnixMs: scheduler.now(),
      };
      emit();
    } catch {
      if (
        controller.signal.aborted ||
        subscriberCount === 0 ||
        generation !== readGeneration ||
        snapshot.sourceId !== sourceId
      ) {
        return;
      }
      snapshot = { ...snapshot, status: "error" };
      emit();
    } finally {
      if (activeController === controller) {
        activeController = null;
        if (subscriberCount > 0 && generation === readGeneration) {
          scheduleNext();
        }
      }
    }
  };

  return {
    getSnapshot: () => snapshot,
    subscribe(listener: () => void) {
      listeners.add(listener);
      subscriberCount += 1;
      if (subscriberCount === 1) {
        generation += 1;
        void readCurrentSource();
      }
      let active = true;
      return () => {
        if (!active) return;
        active = false;
        listeners.delete(listener);
        subscriberCount -= 1;
        if (subscriberCount === 0) {
          generation += 1;
          stopCurrentRead();
          snapshot = initialSnapshot(snapshot.sourceId);
        }
      };
    },
    selectSource(sourceId: TerminalSourceId) {
      if (snapshot.sourceId === sourceId) return;
      generation += 1;
      stopCurrentRead();
      snapshot = initialSnapshot(sourceId);
      emit();
      if (subscriberCount > 0 && !paused) void readCurrentSource();
    },
    setPaused(nextPaused: boolean) {
      if (paused === nextPaused) return;
      paused = nextPaused;
      if (paused) {
        stopCurrentRead();
      } else if (subscriberCount > 0) {
        void readCurrentSource();
      }
    },
    dispose() {
      subscriberCount = 0;
      generation += 1;
      stopCurrentRead();
      listeners.clear();
      snapshot = initialSnapshot(snapshot.sourceId);
    },
  };
}

export type TerminalCoordinator = ReturnType<typeof createTerminalCoordinator>;
