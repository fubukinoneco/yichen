import type {
  BeichenConversationTerminalDelivery,
  BeichenConversationUpdate,
} from "../../../../../.tmp/yichen-contracts/index.js";
import type { AiConversationAttachment } from "../../ai/ai-floating-state.js";
import type { NotificationInput } from "../../notifications/notification-center.js";
import {
  type beichenRuntime,
  stableBeichenErrorCode,
} from "../../platform/beichen-runtime.js";
import type { BeichenOutboundNotification } from "../../platform/runtime-events.js";

export const VISION_CONTROL_SENTINEL_REQUEST_PREFIX = "vision-poll-";
const VISION_CONTROL_SENTINEL_SESSION_PREFIX = "vision-control-sentinel-";
const POLL_WAIT_MS = 10 * 60_000;
const WARNING_COOLDOWN_MS = 60_000;
const EARLY_ALERT_LIMIT = 4;
const TARGET_UNAVAILABLE = "beichen.vision_control_target_unavailable";

type PollAdmission = Awaited<
  ReturnType<typeof beichenRuntime.readVisionControlPollAdmission>
>;
type PollAlert = Pick<
  BeichenOutboundNotification,
  "session_id" | "delivery_id" | "text"
>;
type PollOperation = Readonly<{
  requestId: () => string;
  isCurrent: () => boolean;
  capture: (requestId: string) => Promise<AiConversationAttachment>;
  prepare: (
    requestId: string,
    snapshot: AiConversationAttachment,
  ) => () => Promise<PollAdmission>;
  targetUnavailable: (isCurrent: () => boolean) => Promise<void>;
}>;
type PollPort = Readonly<{
  readAdmission: typeof beichenRuntime.readVisionControlPollAdmission;
  cancel: typeof beichenRuntime.cancel;
  discard: typeof beichenRuntime.discardAttachment;
  notify: (notification: NotificationInput) => void;
}>;
type Poll = {
  requestId: string;
  operation: PollOperation;
  phase: "staging" | "dispatched" | "admitted" | "releasing";
  snapshot: AiConversationAttachment | null;
  sessionId: string | null;
  stopRequested: boolean;
  blocked: "unknown" | "waiting" | null;
  reportedBlock: boolean;
  cancelLevel: 0 | 1 | 2;
  cancelling: boolean;
  lookup: Promise<boolean> | null;
  deadline: ReturnType<typeof setTimeout>;
  earlyAlerts: Map<string, PollAlert>;
};

const warnings = {
  failed: "视觉轮询未能完成，下次将按设定间隔重试",
  cleanup: "未确认临时轮询截图已清理",
  unknown: "未能确认上一轮视觉轮询是否已提交，暂不发起新的轮询",
  waiting: "上一轮视觉轮询尚未确认结束，暂不发起新的轮询",
} as const;

export function isVisionControlSentinelSession(sessionId: string): boolean {
  return sessionId.startsWith(VISION_CONTROL_SENTINEL_SESSION_PREFIX);
}

export function isVisionControlSentinelRequest(requestId: string): boolean {
  return requestId.startsWith(VISION_CONTROL_SENTINEL_REQUEST_PREFIX);
}

function sessionMatchesRequest(
  sessionId: unknown,
  requestId: string,
): sessionId is string {
  const suffix = `-${requestId}`;
  return (
    typeof sessionId === "string" &&
    isVisionControlSentinelSession(sessionId) &&
    sessionId.endsWith(suffix) &&
    /^[0-9a-f]{16}$/u.test(
      sessionId.slice(
        VISION_CONTROL_SENTINEL_SESSION_PREFIX.length,
        -suffix.length,
      ),
    )
  );
}

function isTerminal(update: BeichenConversationUpdate): boolean {
  return (
    update.kind === "completed" ||
    update.kind === "failed" ||
    update.kind === "cancelled"
  );
}

/** One slot stays owned until a certain rejection or a correlated terminal result. */
export function createVisionControlPollLifecycle(port: PollPort) {
  let active: Poll | null = null;
  const warnedAt = new Map<keyof typeof warnings, number>();

  function usable(poll: Poll): boolean {
    return active === poll && !poll.stopRequested && poll.operation.isCurrent();
  }

  function notify(message: string, durationMs: number): void {
    port.notify({
      source: "北辰中枢·视觉轮询",
      message,
      level: "warning",
      durationMs,
    });
  }

  function report(kind: keyof typeof warnings): boolean {
    const now = Date.now();
    if (now - (warnedAt.get(kind) ?? -Infinity) < WARNING_COOLDOWN_MS)
      return false;
    warnedAt.set(kind, now);
    notify(warnings[kind], 5_000);
    return true;
  }

  function warn(poll: Poll, kind: "failed" | "cleanup"): void {
    if (usable(poll)) report(kind);
  }

  function reportBlocked(poll: Poll): void {
    if (poll.blocked !== null && !poll.reportedBlock) {
      poll.reportedBlock = report(poll.blocked);
    }
  }

  function finish(poll: Poll): void {
    if (active !== poll) return;
    clearTimeout(poll.deadline);
    active = null;
  }

  function cancelIfPossible(poll: Poll): void {
    if (
      active !== poll ||
      !poll.stopRequested ||
      poll.cancelling ||
      poll.phase === "staging" ||
      poll.phase === "releasing"
    )
      return;
    const level = poll.phase === "admitted" ? 2 : 1;
    if (poll.cancelLevel >= level) return;
    poll.cancelLevel = level;
    poll.cancelling = true;
    void port
      .cancel(poll.requestId)
      .then(
        (receipt) => {
          if (receipt?.accepted === true) poll.cancelLevel = 2;
        },
        () => undefined,
      )
      .finally(() => {
        poll.cancelling = false;
        // A pre-admission cancellation miss can race a later accepted receipt.
        cancelIfPossible(poll);
      });
  }

  function requestStop(poll: Poll): void {
    poll.stopRequested = true;
    poll.earlyAlerts.clear();
    cancelIfPossible(poll);
  }

  async function releaseUnsent(
    poll: Poll,
    failureCode?: string,
  ): Promise<void> {
    if (active !== poll) return;
    poll.phase = "releasing";
    try {
      if (poll.snapshot !== null) {
        await port
          .discard(poll.snapshot.attachmentId)
          .catch(() => warn(poll, "cleanup"));
      }
      if (failureCode === undefined || !usable(poll)) return;
      if (failureCode === TARGET_UNAVAILABLE) {
        await poll.operation
          .targetUnavailable(() => usable(poll))
          .catch(() => warn(poll, "failed"));
      } else {
        warn(poll, "failed");
      }
    } finally {
      finish(poll);
    }
  }

  function showEarlyAlerts(poll: Poll, sessionId: string): void {
    for (const alert of poll.earlyAlerts.values()) {
      if (alert.session_id === sessionId && usable(poll))
        notify(alert.text, 8_000);
    }
    poll.earlyAlerts.clear();
  }

  async function acceptAdmission(
    poll: Poll,
    receipt: PollAdmission,
  ): Promise<boolean> {
    if (active !== poll || poll.phase === "releasing") return true;
    if (receipt?.request_id !== poll.requestId) return false;
    if (
      receipt.status === "accepted" &&
      sessionMatchesRequest(receipt.session_id, poll.requestId)
    ) {
      if (poll.sessionId !== null && poll.sessionId !== receipt.session_id)
        return false;
      poll.phase = "admitted";
      poll.sessionId = receipt.session_id;
      if (usable(poll)) showEarlyAlerts(poll, receipt.session_id);
      else requestStop(poll);
      return true;
    }
    if (
      receipt.status === "rejected" &&
      typeof receipt.code === "string" &&
      poll.phase === "dispatched"
    ) {
      await releaseUnsent(poll, receipt.code);
      return true;
    }
    return false;
  }

  function reconcileAdmission(poll: Poll): Promise<boolean> {
    if (
      active !== poll ||
      poll.phase === "releasing" ||
      poll.sessionId !== null
    )
      return Promise.resolve(true);
    if (poll.phase === "staging") return Promise.resolve(false);
    return (poll.lookup ??= port
      .readAdmission(poll.requestId)
      .then(
        async (receipt) =>
          (await acceptAdmission(poll, receipt)) || poll.phase === "admitted",
      )
      .catch(() => poll.phase === "admitted")
      .finally(() => {
        poll.lookup = null;
      }));
  }

  async function execute(poll: Poll): Promise<void> {
    let submit: () => Promise<PollAdmission>;
    try {
      poll.snapshot = await poll.operation.capture(poll.requestId);
      if (!usable(poll)) {
        await releaseUnsent(poll);
        return;
      }
      submit = poll.operation.prepare(poll.requestId, poll.snapshot);
    } catch (cause) {
      await releaseUnsent(
        poll,
        stableBeichenErrorCode(cause, "beichen.capture_failed"),
      );
      return;
    }
    if (!usable(poll)) {
      await releaseUnsent(poll);
      return;
    }
    poll.phase = "dispatched";
    try {
      if (await acceptAdmission(poll, await submit())) return;
    } catch {
      // A lost or malformed send response does not prove that the request was rejected.
    }
    if ((await reconcileAdmission(poll)) || active !== poll) return;
    poll.blocked ??= "unknown";
    if (usable(poll)) reportBlocked(poll);
    requestStop(poll);
  }

  function terminal(poll: Poll, update: BeichenConversationUpdate): void {
    if (update.kind === "failed") warn(poll, "failed");
    finish(poll);
  }

  return {
    run(operation: PollOperation): void {
      if (!operation.isCurrent()) return;
      if (active !== null) {
        reportBlocked(active);
        return;
      }
      let requestId: string;
      try {
        requestId = operation.requestId();
      } catch {
        report("failed");
        return;
      }
      const poll: Poll = {
        requestId,
        operation,
        phase: "staging",
        snapshot: null,
        sessionId: null,
        stopRequested: false,
        blocked: null,
        reportedBlock: false,
        cancelLevel: 0,
        cancelling: false,
        lookup: null,
        earlyAlerts: new Map(),
        deadline: setTimeout(() => {
          if (active !== poll) return;
          poll.blocked ??= "waiting";
          if (usable(poll)) reportBlocked(poll);
          requestStop(poll);
          void reconcileAdmission(poll);
        }, POLL_WAIT_MS),
      };
      active = poll;
      void execute(poll);
    },
    invalidate(): void {
      if (active !== null) requestStop(active);
    },
    invalidateStale(): void {
      if (active !== null && !active.operation.isCurrent()) requestStop(active);
    },
    acceptUpdate(update: BeichenConversationUpdate): void {
      const poll = active;
      if (
        poll === null ||
        update.request_id !== poll.requestId ||
        poll.phase === "staging" ||
        poll.phase === "releasing"
      )
        return;
      if (isTerminal(update)) terminal(poll, update);
      else if (update.kind === "started") {
        poll.phase = "admitted";
        if (!usable(poll)) requestStop(poll);
      }
    },
    acceptTerminalDelivery(
      delivery: BeichenConversationTerminalDelivery,
    ): void {
      const poll = active;
      if (
        poll === null ||
        delivery.delivery_id !== poll.requestId ||
        poll.phase === "staging" ||
        poll.phase === "releasing" ||
        !sessionMatchesRequest(delivery.session_id, poll.requestId) ||
        (poll.sessionId !== null && poll.sessionId !== delivery.session_id)
      )
        return;
      const update = delivery.updates.find(
        (item) => item.request_id === poll.requestId && isTerminal(item),
      );
      if (!update) return;
      showEarlyAlerts(poll, delivery.session_id);
      terminal(poll, update);
    },
    acceptOutbound(alert: PollAlert): void {
      const poll = active;
      if (poll === null || !usable(poll)) return;
      if (poll.sessionId === alert.session_id) notify(alert.text, 8_000);
      else if (
        poll.sessionId === null &&
        (poll.phase === "dispatched" || poll.phase === "admitted") &&
        sessionMatchesRequest(alert.session_id, poll.requestId) &&
        poll.earlyAlerts.size < EARLY_ALERT_LIMIT
      ) {
        // Session shape only bounds the buffer; it cannot authorize a notification.
        poll.earlyAlerts.set(alert.delivery_id, alert);
      }
    },
  };
}
