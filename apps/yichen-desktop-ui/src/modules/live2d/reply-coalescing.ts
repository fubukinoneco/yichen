export const LIVE2D_REPLY_FLUSH_MS = 180;

export type Live2dReplyExpiryScheduler = Readonly<{
  now: () => number;
  schedule: (callback: () => void, delayMs: number) => number;
  cancel: (timerId: number) => void;
}>;

export type Live2dReplyExpiryController = Readonly<{
  show: (durationMs: number) => void;
  pause: () => void;
  resume: () => void;
  clear: () => void;
}>;

export function createLive2dReplyExpiryController(
  scheduler: Live2dReplyExpiryScheduler,
  onExpire: () => void,
): Live2dReplyExpiryController {
  let timerId: number | null = null;
  let deadlineMs = 0;
  let remainingMs: number | null = null;
  let paused = false;

  const cancelTimer = () => {
    if (timerId !== null) scheduler.cancel(timerId);
    timerId = null;
    deadlineMs = 0;
  };
  const arm = (delayMs: number) => {
    cancelTimer();
    const boundedDelay = Math.max(0, delayMs);
    deadlineMs = scheduler.now() + boundedDelay;
    remainingMs = null;
    timerId = scheduler.schedule(() => {
      timerId = null;
      deadlineMs = 0;
      onExpire();
    }, boundedDelay);
  };

  return {
    show(durationMs) {
      cancelTimer();
      remainingMs = Math.max(0, durationMs);
      if (!paused) arm(remainingMs);
    },
    pause() {
      if (paused) return;
      paused = true;
      if (timerId !== null) {
        remainingMs = Math.max(0, deadlineMs - scheduler.now());
        cancelTimer();
      }
    },
    resume() {
      if (!paused) return;
      paused = false;
      if (remainingMs !== null) arm(remainingMs);
    },
    clear() {
      cancelTimer();
      remainingMs = null;
    },
  };
}

export function isLive2dReplyContinuation(
  previous: string,
  next: string,
): boolean {
  return previous !== "" && next.startsWith(previous);
}

export function isLive2dReplyFromCurrentRun(
  replyRequestId: string | null,
  activeRequestId: string | null,
  previousActiveRequestId: string | null,
): boolean {
  return (
    replyRequestId !== null &&
    (replyRequestId === activeRequestId ||
      replyRequestId === previousActiveRequestId)
  );
}

export function live2dReplyOwnsActivityCue(
  replyCueRequestId: string | null,
  activeRequestId: string | null,
): boolean {
  return (
    replyCueRequestId !== null &&
    activeRequestId !== null &&
    replyCueRequestId === activeRequestId
  );
}
