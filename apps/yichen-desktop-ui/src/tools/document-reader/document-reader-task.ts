export const DOCUMENT_READER_MAX_HEAVY_OPENS = 2;
export const DOCUMENT_READER_MAX_PENDING_HEAVY_OPENS = 8;
export const DOCUMENT_READER_STALLED_PHASE_TIMEOUT_MS = 5 * 60 * 1000;

export type DocumentReaderTaskState =
  | "queued"
  | "running"
  | "succeeded"
  | "failed"
  | "cancelled";

export type DocumentReaderTaskPhase =
  | "queued"
  | "reading"
  | "hashing"
  | "detecting"
  | "decompressing"
  | "parsing"
  | "sanitizing"
  | "indexing"
  | "ready";

export type DocumentReaderTaskSnapshot = Readonly<{
  operationId: string;
  state: DocumentReaderTaskState;
  phase: DocumentReaderTaskPhase;
  completedUnits: number | null;
  totalUnits: number | null;
  queuePosition: number | null;
  cancellable: boolean;
}>;

export type DocumentReaderTaskProgress = Readonly<{
  phase: Exclude<DocumentReaderTaskPhase, "queued" | "ready">;
  completedUnits?: number | null;
  totalUnits?: number | null;
}>;

export type DocumentReaderTaskHandle<T> = Readonly<{
  snapshot(): DocumentReaderTaskSnapshot;
  subscribe(listener: () => void): () => void;
  result: Promise<T>;
  cancel(): void;
}>;

type TaskExecutor<T> = (
  context: Readonly<{
    signal: AbortSignal;
    report(progress: DocumentReaderTaskProgress): void;
  }>,
) => Promise<T>;

type QueuedTask<T> = {
  ownerKey: string;
  controller: AbortController | null;
  update(next: Partial<DocumentReaderTaskSnapshot>): void;
  executor: TaskExecutor<T> | null;
  resolve(value: T): void;
  reject(error: unknown): void;
  settled: boolean;
  watchdog: ReturnType<typeof globalThis.setTimeout> | null;
};

const pending: QueuedTask<unknown>[] = [];
const pendingOwnerTurns: string[] = [];
let activeHeavyOpens = 0;
let lastOwnerKey: string | null = null;
let nextOperationId = 1;

export function trackDocumentReaderTask<T>(
  ownerKey: string,
  heavy: boolean,
  executor: TaskExecutor<T>,
): DocumentReaderTaskHandle<T> {
  const operationId = `reader-open-${nextOperationId}`;
  nextOperationId += 1;
  const listeners = new Set<() => void>();
  let snapshot: DocumentReaderTaskSnapshot = Object.freeze({
    operationId,
    state: heavy ? "queued" : "running",
    phase: heavy ? "queued" : "reading",
    completedUnits: null,
    totalUnits: null,
    queuePosition: heavy ? 1 : null,
    cancellable: true,
  });
  const update = (next: Partial<DocumentReaderTaskSnapshot>) => {
    snapshot = Object.freeze({ ...snapshot, ...next });
    for (const listener of [...listeners]) {
      try {
        listener();
      } catch {
        // Observers must not be able to corrupt scheduler accounting.
      }
    }
    if (
      snapshot.state === "succeeded" ||
      snapshot.state === "failed" ||
      snapshot.state === "cancelled"
    ) {
      listeners.clear();
    }
  };
  const controller = new AbortController();
  let resolveResult!: (value: T) => void;
  let rejectResult!: (error: unknown) => void;
  const result = new Promise<T>((resolve, reject) => {
    resolveResult = resolve;
    rejectResult = reject;
  });
  const task: QueuedTask<T> = {
    ownerKey,
    controller,
    update,
    executor,
    resolve: resolveResult,
    reject: rejectResult,
    settled: false,
    watchdog: null,
  };

  if (heavy) {
    if (
      activeHeavyOpens >= DOCUMENT_READER_MAX_HEAVY_OPENS &&
      pending.length >= DOCUMENT_READER_MAX_PENDING_HEAVY_OPENS
    ) {
      const error = new Error("document_reader.open_queue_full");
      if (settle(task, { state: "failed" })) task.reject(error);
    } else if (activeHeavyOpens < DOCUMENT_READER_MAX_HEAVY_OPENS) {
      startHeavyTask(task as QueuedTask<unknown>);
    } else {
      pending.push(task as QueuedTask<unknown>);
      if (!pendingOwnerTurns.includes(ownerKey)) {
        pendingOwnerTurns.push(ownerKey);
      }
      updateQueuePositions();
    }
  } else {
    startTask(task, false);
  }

  return Object.freeze({
    snapshot: () => snapshot,
    subscribe: (listener: () => void) => {
      if (task.settled) return () => undefined;
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    result,
    cancel: () => {
      if (task.settled) return;
      const cause = new DOMException(
        "The reader operation was cancelled.",
        "AbortError",
      );
      const queuedIndex = pending.indexOf(task as QueuedTask<unknown>);
      if (queuedIndex >= 0) {
        pending.splice(queuedIndex, 1);
        removeOwnerTurnWhenEmpty(task.ownerKey);
        task.controller?.abort(cause);
        settleCancelled(task, cause);
        updateQueuePositions();
        drainQueue();
        return;
      }
      task.controller?.abort(cause);
      settleCancelled(task, cause);
    },
  });
}

function startHeavyTask(task: QueuedTask<unknown>): void {
  activeHeavyOpens += 1;
  lastOwnerKey = task.ownerKey;
  startTask(task, true);
}

function startTask<T>(task: QueuedTask<T>, heavy: boolean): void {
  task.update({
    state: "running",
    phase: "reading",
    queuePosition: null,
  });
  const controller = task.controller;
  const executor = task.executor;
  task.executor = null;
  if (controller === null || executor === null) {
    if (heavy) releaseHeavyTask();
    const error = new Error("document_reader.task_invalid_state");
    if (settle(task, { state: "failed" })) task.reject(error);
    return;
  }
  const resetWatchdog = () => {
    if (task.settled || controller.signal.aborted) return;
    if (task.watchdog !== null) globalThis.clearTimeout(task.watchdog);
    task.watchdog = globalThis.setTimeout(() => {
      if (task.settled) return;
      const cause = new Error("document_reader.phase_stalled");
      controller.abort(cause);
      settleCancelled(task, cause);
    }, DOCUMENT_READER_STALLED_PHASE_TIMEOUT_MS);
  };
  let execution: Promise<T>;
  try {
    resetWatchdog();
    execution = Promise.resolve(
      executor({
        signal: controller.signal,
        report: (progress) => {
          if (task.settled || controller.signal.aborted) return;
          resetWatchdog();
          task.update({
            phase: progress.phase,
            completedUnits: progress.completedUnits ?? null,
            totalUnits: progress.totalUnits ?? null,
          });
        },
      }),
    );
  } catch (error) {
    execution = Promise.reject(error);
  }
  void execution.then(
    (value) => {
      if (heavy) releaseHeavyTask();
      if (task.settled) return;
      if (controller.signal.aborted) {
        settleCancelled(task, controller.signal.reason);
        return;
      }
      if (settle(task, { state: "succeeded", phase: "ready" })) {
        task.resolve(value);
      }
    },
    (error) => {
      if (heavy) releaseHeavyTask();
      if (task.settled) return;
      if (controller.signal.aborted) {
        settleCancelled(task, controller.signal.reason ?? error);
        return;
      }
      if (settle(task, { state: "failed" })) task.reject(error);
    },
  );
}

function settle<T>(
  task: QueuedTask<T>,
  next: Partial<DocumentReaderTaskSnapshot>,
): boolean {
  if (task.settled) return false;
  task.settled = true;
  if (task.watchdog !== null) {
    globalThis.clearTimeout(task.watchdog);
    task.watchdog = null;
  }
  task.controller = null;
  task.executor = null;
  task.update({
    ...next,
    cancellable: false,
    queuePosition: null,
  });
  return true;
}

function settleCancelled<T>(task: QueuedTask<T>, cause?: unknown): void {
  if (settle(task, { state: "cancelled" })) {
    task.reject(
      cause ??
        new DOMException("The reader operation was cancelled.", "AbortError"),
    );
  }
}

function releaseHeavyTask(): void {
  activeHeavyOpens -= 1;
  drainQueue();
  if (activeHeavyOpens === 0 && pending.length === 0) {
    lastOwnerKey = null;
    pendingOwnerTurns.length = 0;
  }
}

function drainQueue(): void {
  while (
    activeHeavyOpens < DOCUMENT_READER_MAX_HEAVY_OPENS &&
    pending.length > 0
  ) {
    const next = takeNextPendingTask();
    if (next === undefined || next.settled) continue;
    startHeavyTask(next);
  }
  updateQueuePositions();
}

function updateQueuePositions(): void {
  projectPendingDispatchOrder().forEach((task, index) => {
    task.update({ queuePosition: index + 1 });
  });
}

function takeNextPendingTask(): QueuedTask<unknown> | undefined {
  while (pending.length > 0) {
    if (pendingOwnerTurns.length === 0) rebuildOwnerTurns();
    let ownerIndex = 0;
    if (pendingOwnerTurns.length > 1 && pendingOwnerTurns[0] === lastOwnerKey) {
      ownerIndex = 1;
    }
    const [ownerKey] = pendingOwnerTurns.splice(ownerIndex, 1);
    if (ownerKey === undefined) return undefined;
    const taskIndex = pending.findIndex((task) => task.ownerKey === ownerKey);
    if (taskIndex < 0) continue;
    const [task] = pending.splice(taskIndex, 1);
    if (pending.some((candidate) => candidate.ownerKey === ownerKey)) {
      pendingOwnerTurns.push(ownerKey);
    }
    return task;
  }
  return undefined;
}

function projectPendingDispatchOrder(): QueuedTask<unknown>[] {
  const remaining = [...pending];
  const ownerTurns = [...pendingOwnerTurns];
  const projected: QueuedTask<unknown>[] = [];
  let projectedLastOwner = lastOwnerKey;
  while (remaining.length > 0) {
    if (ownerTurns.length === 0) {
      for (const task of remaining) {
        if (!ownerTurns.includes(task.ownerKey)) ownerTurns.push(task.ownerKey);
      }
    }
    let ownerIndex = 0;
    if (ownerTurns.length > 1 && ownerTurns[0] === projectedLastOwner) {
      ownerIndex = 1;
    }
    const [ownerKey] = ownerTurns.splice(ownerIndex, 1);
    if (ownerKey === undefined) break;
    const taskIndex = remaining.findIndex((task) => task.ownerKey === ownerKey);
    if (taskIndex < 0) continue;
    const [task] = remaining.splice(taskIndex, 1);
    if (task !== undefined) projected.push(task);
    if (remaining.some((candidate) => candidate.ownerKey === ownerKey)) {
      ownerTurns.push(ownerKey);
    }
    projectedLastOwner = ownerKey;
  }
  return projected;
}

function removeOwnerTurnWhenEmpty(ownerKey: string): void {
  if (pending.some((task) => task.ownerKey === ownerKey)) return;
  const ownerIndex = pendingOwnerTurns.indexOf(ownerKey);
  if (ownerIndex >= 0) pendingOwnerTurns.splice(ownerIndex, 1);
}

function rebuildOwnerTurns(): void {
  for (const task of pending) {
    if (!pendingOwnerTurns.includes(task.ownerKey)) {
      pendingOwnerTurns.push(task.ownerKey);
    }
  }
}

export function documentReaderTaskSchedulerSnapshot(): Readonly<{
  activeHeavyOpens: number;
  pendingHeavyOpens: number;
}> {
  return Object.freeze({
    activeHeavyOpens,
    pendingHeavyOpens: pending.length,
  });
}
