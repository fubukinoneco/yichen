import { DesktopRuntimeError } from "./ipc-client.js";
import type {
  ResourceManagerIndexActivityLoadResult,
  ResourceManagerIndexBatchActivity,
  ResourceManagerIndexClassificationConfirmationRequest,
  ResourceManagerIndexClassificationConfirmationResult,
  ResourceManagerIndexControlRequest,
  ResourceManagerIndexControlResult,
  ResourceManagerRuntimePort,
} from "./resource-manager-runtime.js";

const TERMINAL_ACTIVITY_LIMIT = 8;
const CHANGED_REFRESH_DELAY_MS = 1_500;
const STEADY_REFRESH_DELAY_MS = 3_000;
const MAX_REFRESH_DELAY_MS = 5_000;
const PAUSED_REFRESH_DELAY_MS = 5_000;
const ERROR_REFRESH_DELAY_MS = 5_000;
const MAX_ERROR_REFRESH_DELAY_MS = 30_000;

export type ResourceIndexActivityRuntimePort = Pick<
  ResourceManagerRuntimePort,
  "loadIndexActivity" | "controlIndex" | "confirmIndexClassification"
>;

export type ResourceIndexActivityScheduler = Readonly<{
  setTimeout: (callback: () => void, delayMs: number) => unknown;
  clearTimeout: (timerId: unknown) => void;
}>;

export type ResourceIndexActivityStoreSnapshot = Readonly<{
  result: ResourceManagerIndexActivityLoadResult | null;
  loading: boolean;
  refreshing: boolean;
  controllingBatchId: string | null;
  confirmingRunId: string | null;
  error: string | null;
}>;

export type ResourceIndexActivityNoticeKind =
  | "normal_wait"
  | "action_required"
  | "failure";

export type ResourceIndexActivityNotice = Readonly<{
  batchId: string;
  runId: string | null;
  feedbackCode: string;
  kind: ResourceIndexActivityNoticeKind;
  semanticKey: string;
}>;

const ACTION_REQUIRED_FEEDBACK_CODES = new Set([
  "resource.index_waiting_for_confirmation",
  "resource.index_waiting_for_default_model",
  "resource.index_waiting_for_bound_model",
  "resource.index_credential_unavailable",
  "resource.index_model_output_budget_exhausted",
  "resource.index_llm_output_invalid",
  "resource.index_accepted_invocation_not_found",
  "resource.index_ambiguous_submission_not_found",
  "resource.index_source_changed",
  "resource.index_source_entry_limit_exceeded",
  "resource.index_source_depth_limit_exceeded",
]);

const FAILURE_FEEDBACK_CODES = new Set([
  "resource.index_storage_unavailable",
  "resource.index_write_failed",
  "resource.index_llm_route_unresolved",
  "resource.index_llm_route_mismatch",
]);

const QUIET_FEEDBACK_CODES = new Set([
  "resource.stage1_direct.boundary",
  "resource.stage1_direct.research",
  "resource.stage1_direct.verification",
  "resource.stage1_direct.review_ready",
  "resource.index_classification_confirmed",
  "resource.index_paused",
  "resource.index_resumed",
  "resource.index_cancelled",
  "resource.index_completed",
  "resource.index_completed_with_gaps",
]);

type ActivityListener = (snapshot: ResourceIndexActivityStoreSnapshot) => void;

const defaultScheduler: ResourceIndexActivityScheduler = {
  setTimeout: (callback, delayMs) => globalThis.setTimeout(callback, delayMs),
  clearTimeout: (timerId) =>
    globalThis.clearTimeout(
      timerId as ReturnType<typeof globalThis.setTimeout>,
    ),
};

const initialSnapshot = (): ResourceIndexActivityStoreSnapshot => ({
  result: null,
  loading: true,
  refreshing: false,
  controllingBatchId: null,
  confirmingRunId: null,
  error: null,
});

export type ResourceIndexActivityTerminalStatus =
  | "completed"
  | "failed"
  | "cancelled";

export function resourceIndexActivityTerminalStatus(
  activity: ResourceManagerIndexBatchActivity,
): ResourceIndexActivityTerminalStatus | null {
  const batchStatus = activity.batch.status;
  if (
    batchStatus === "completed" ||
    batchStatus === "failed" ||
    batchStatus === "cancelled"
  ) {
    return batchStatus;
  }
  const progressStatus = activity.progress.status;
  return progressStatus === "completed" ||
    progressStatus === "failed" ||
    progressStatus === "cancelled"
    ? progressStatus
    : null;
}

export function resourceIndexActivityIsLive(
  activity: ResourceManagerIndexBatchActivity,
): boolean {
  if (resourceIndexActivityTerminalStatus(activity) !== null) return false;
  const control = activity.progress.control.state;
  if (
    control === "pause_requested" ||
    control === "cancel_requested" ||
    control === "committing"
  ) {
    return true;
  }
  if (control === "paused" || control === "cancelled") return false;
  return (
    activity.progress.status === "queued" ||
    activity.progress.status === "running" ||
    activity.progress.status === "waiting_for_channel"
  );
}

export function resourceIndexActivityNotice(
  activity: ResourceManagerIndexBatchActivity,
): ResourceIndexActivityNotice | null {
  const currentRun =
    activity.run_progress.find(
      (run) => run.run_id === activity.progress.current_run_id,
    ) ??
    activity.run_progress.reduce<(typeof activity.run_progress)[number] | null>(
      (latest, run) =>
        latest === null || run.updated_at_unix_ms > latest.updated_at_unix_ms
          ? run
          : latest,
      null,
    );
  const runFailed = currentRun?.status === "failed";
  const activityFailed =
    activity.batch.status === "failed" || activity.progress.status === "failed";
  const terminalFailure = runFailed || activityFailed;
  const lifecycleSettled =
    activity.progress.control.state === "paused" ||
    activity.progress.control.state === "cancelled" ||
    activity.batch.status === "completed" ||
    activity.batch.status === "cancelled" ||
    activity.progress.status === "completed" ||
    activity.progress.status === "cancelled";
  if (!terminalFailure && lifecycleSettled) return null;
  const hasPendingConfirmation =
    activity.pending_classification_confirmation_total_count > 0 ||
    activity.pending_classification_confirmations.length > 0;
  const pendingConfirmationRunId =
    activity.pending_classification_confirmations[0]?.run_id ?? null;
  const feedbackCode = hasPendingConfirmation
    ? "resource.index_waiting_for_confirmation"
    : terminalFailure
      ? (currentRun?.last_feedback_code ?? activity.progress.last_feedback_code)
      : (currentRun?.waiting_reason ??
        activity.progress.waiting_reason ??
        currentRun?.last_feedback_code ??
        activity.progress.last_feedback_code);
  if (feedbackCode === null || QUIET_FEEDBACK_CODES.has(feedbackCode)) {
    return null;
  }
  const kind: ResourceIndexActivityNoticeKind =
    ACTION_REQUIRED_FEEDBACK_CODES.has(feedbackCode)
      ? "action_required"
      : terminalFailure || FAILURE_FEEDBACK_CODES.has(feedbackCode)
        ? "failure"
        : resourceIndexActivityIsLive(activity)
          ? "normal_wait"
          : "failure";
  const runId = pendingConfirmationRunId ?? currentRun?.run_id ?? null;
  return {
    batchId: activity.batch.batch_id,
    runId,
    feedbackCode,
    kind,
    semanticKey: [
      activity.batch.batch_id,
      runId ?? "batch",
      kind,
      feedbackCode,
    ].join(":"),
  };
}

export function resourceIndexActivityNotices(
  result: ResourceManagerIndexActivityLoadResult | null,
): ReadonlyArray<ResourceIndexActivityNotice> {
  if (result === null) return [];
  return result.activities.flatMap((activity) => {
    const notice = resourceIndexActivityNotice(activity);
    return notice === null ? [] : [notice];
  });
}

export function resourceIndexActivityFingerprint(
  result: ResourceManagerIndexActivityLoadResult,
): string {
  return result.activities
    .map((activity) => {
      const runRevisions = activity.run_progress
        .map((run) => `${run.run_id}@${run.revision}`)
        .join(",");
      const batchRoute =
        activity.batch_frozen_route === null
          ? "none"
          : [
              activity.batch_frozen_route.selection_kind,
              activity.batch_frozen_route.channel_id,
              activity.batch_frozen_route.model_id,
              activity.batch_frozen_route.definition_fingerprint,
            ].join("/");
      const checkpoints = activity.run_checkpoints
        .map((checkpoint) =>
          [
            checkpoint.run_id,
            checkpoint.invocation_phase,
            checkpoint.invocation_generation,
            checkpoint.step_id,
            checkpoint.current_action_kind,
            checkpoint.current_action_step_id,
            checkpoint.invocation_matches_current_action,
            checkpoint.web_search_failure_count,
            checkpoint.web_search_failure_limit,
            checkpoint.pipeline_id,
            checkpoint.pipeline_version,
            checkpoint.plan_hash,
            checkpoint.node_id,
            checkpoint.completed_steps,
            checkpoint.frozen_route.selection_kind,
            checkpoint.frozen_route.channel_id,
            checkpoint.frozen_route.model_id,
            checkpoint.frozen_route.definition_fingerprint,
          ].join("/"),
        )
        .join(",");
      return [
        activity.batch.batch_id,
        activity.progress.control.revision,
        activity.progress.updated_at_unix_ms,
        runRevisions,
        activity.pipeline_id,
        activity.pipeline_version,
        activity.pipeline_fingerprint,
        activity.pipeline_display_name,
        activity.execution_route_state,
        batchRoute,
        checkpoints,
        activity.pending_classification_confirmation_total_count,
        activity.pending_classification_confirmations
          .map(
            (confirmation) =>
              `${confirmation.run_id}@${confirmation.expected_progress_revision}`,
          )
          .join(","),
      ].join(":");
    })
    .join("|");
}

export function createResourceIndexActivityStore(
  runtime: ResourceIndexActivityRuntimePort,
  scheduler: ResourceIndexActivityScheduler = defaultScheduler,
) {
  let snapshot = initialSnapshot();
  let timerId: unknown | null = null;
  let inFlight: Promise<void> | null = null;
  let queuedRefresh: Promise<void> | null = null;
  let failureCount = 0;
  let unchangedCount = 0;
  let fingerprint: string | null = null;
  let authoritativeMutationEpoch = 0;
  const listeners = new Map<ActivityListener, boolean>();

  const emit = () => {
    for (const listener of listeners.keys()) listener(snapshot);
  };

  const hasVisibleListener = () =>
    [...listeners.values()].some((visible) => visible);

  const clearTimer = () => {
    if (timerId === null) return;
    scheduler.clearTimeout(timerId);
    timerId = null;
  };

  const hasLiveActivity = () =>
    (snapshot.result?.has_active_work ?? false) ||
    (snapshot.result?.activities.some(resourceIndexActivityIsLive) ?? false);

  const hasPausedActivity = () =>
    snapshot.result?.activities.some(
      (activity) =>
        resourceIndexActivityTerminalStatus(activity) === null &&
        activity.progress.control.state === "paused",
    ) ?? false;

  const nextDelay = () => {
    if (failureCount > 0) {
      return Math.min(
        MAX_ERROR_REFRESH_DELAY_MS,
        ERROR_REFRESH_DELAY_MS * 2 ** Math.min(failureCount - 1, 3),
      );
    }
    if (!hasLiveActivity() && hasPausedActivity()) {
      return PAUSED_REFRESH_DELAY_MS;
    }
    const recommended = snapshot.result?.recommended_poll_after_ms;
    if (recommended !== undefined && Number.isFinite(recommended)) {
      return Math.max(
        CHANGED_REFRESH_DELAY_MS,
        Math.min(MAX_REFRESH_DELAY_MS, Math.round(recommended)),
      );
    }
    if (unchangedCount === 0) return CHANGED_REFRESH_DELAY_MS;
    return Math.min(
      MAX_REFRESH_DELAY_MS,
      STEADY_REFRESH_DELAY_MS + (unchangedCount - 1) * 1_000,
    );
  };

  const schedule = () => {
    clearTimer();
    if (
      !hasVisibleListener() ||
      (failureCount === 0 && !hasLiveActivity() && !hasPausedActivity())
    ) {
      return;
    }
    timerId = scheduler.setTimeout(() => {
      timerId = null;
      void refresh().catch(() => undefined);
    }, nextDelay());
  };

  const refresh = (force = false): Promise<void> => {
    if (!force && !hasVisibleListener()) return Promise.resolve();
    if (inFlight !== null) {
      if (!force) return inFlight;
      if (queuedRefresh !== null) return queuedRefresh;
      const queued = inFlight
        .catch(() => undefined)
        .then(() => {
          if (queuedRefresh === queued) queuedRefresh = null;
          return refresh(true);
        });
      queuedRefresh = queued;
      return queued;
    }
    clearTimer();
    snapshot = {
      ...snapshot,
      loading: snapshot.result === null,
      refreshing: snapshot.result !== null,
    };
    emit();
    const readMutationEpoch = authoritativeMutationEpoch;
    const pending = runtime
      .loadIndexActivity({
        terminal_limit: TERMINAL_ACTIVITY_LIMIT,
        after_revision: snapshot.result?.snapshot_revision ?? null,
      })
      .then((result) => {
        if (readMutationEpoch !== authoritativeMutationEpoch) {
          failureCount = 0;
          snapshot = {
            ...snapshot,
            loading: false,
            refreshing: false,
          };
          emit();
          return;
        }
        const nextResult =
          result.unchanged && snapshot.result !== null
            ? { ...result, activities: snapshot.result.activities }
            : result;
        const nextFingerprint = resourceIndexActivityFingerprint(nextResult);
        unchangedCount =
          fingerprint !== null && fingerprint === nextFingerprint
            ? unchangedCount + 1
            : 0;
        fingerprint = nextFingerprint;
        failureCount = 0;
        snapshot = {
          ...snapshot,
          result: nextResult,
          loading: false,
          refreshing: false,
          error: null,
        };
        emit();
      })
      .catch((cause: unknown) => {
        if (readMutationEpoch !== authoritativeMutationEpoch) {
          snapshot = {
            ...snapshot,
            loading: false,
            refreshing: false,
          };
          emit();
          return;
        }
        failureCount += 1;
        snapshot = {
          ...snapshot,
          loading: false,
          refreshing: false,
          error:
            cause instanceof DesktopRuntimeError
              ? `索引任务状态读取失败，将自动重试（${cause.code}）`
              : "索引任务状态读取失败，将自动重试（resource.index_activity_sync_failed）",
        };
        emit();
        throw cause;
      });
    let tracked: Promise<void>;
    tracked = pending.finally(() => {
      if (inFlight === tracked) inFlight = null;
      schedule();
    });
    inFlight = tracked;
    return tracked;
  };

  return {
    getSnapshot: () => snapshot,
    attach(listener: ActivityListener, visible = true) {
      listeners.set(listener, visible);
      listener(snapshot);
      if (visible) void refresh().catch(() => undefined);
      let active = true;
      return {
        setVisible(nextVisible: boolean) {
          if (!active || listeners.get(listener) === nextVisible) return;
          listeners.set(listener, nextVisible);
          if (nextVisible) {
            void refresh().catch(() => undefined);
          } else {
            schedule();
          }
        },
        dispose() {
          if (!active) return;
          active = false;
          listeners.delete(listener);
          schedule();
        },
      };
    },
    refresh: () => refresh(true),
    async control(
      request: ResourceManagerIndexControlRequest,
    ): Promise<ResourceManagerIndexControlResult> {
      snapshot = {
        ...snapshot,
        controllingBatchId: request.batch_id,
      };
      emit();
      try {
        let effectiveRequest = request;
        let result: ResourceManagerIndexControlResult;
        try {
          result = await runtime.controlIndex(effectiveRequest);
        } catch (cause) {
          if (
            !(cause instanceof DesktopRuntimeError) ||
            cause.code !== "resource.manager_catalog_stale"
          ) {
            throw cause;
          }
          try {
            await refresh(true);
          } catch {
            throw cause;
          }
          const latest = snapshot.result?.activities.find(
            (activity) => activity.batch.batch_id === request.batch_id,
          );
          if (latest === undefined) {
            throw cause;
          }
          effectiveRequest = {
            ...request,
            expected_control_revision: latest.progress.control.revision,
          };
          result = await runtime.controlIndex(effectiveRequest);
        }
        authoritativeMutationEpoch += 1;
        const currentResult = snapshot.result;
        if (currentResult !== null) {
          const nextResult = {
            ...currentResult,
            activities: currentResult.activities.map((activity) =>
              activity.batch.batch_id === request.batch_id
                ? {
                    ...activity,
                    progress: result.progress,
                  }
                : activity,
            ),
          };
          snapshot = {
            ...snapshot,
            result: nextResult,
          };
          fingerprint = resourceIndexActivityFingerprint(nextResult);
          emit();
        }
        // The control response is the durable acknowledgement. Reconciliation
        // must not keep the cancel/pause/resume button busy behind a worker-held
        // database client or a slow activity projection.
        void refresh(true).catch(() => undefined);
        return result;
      } catch (cause) {
        // Preserve the structured control failure and reconcile independently;
        // a blocked read must never delay release of the shared control state.
        void refresh(true).catch(() => undefined);
        throw cause;
      } finally {
        snapshot = { ...snapshot, controllingBatchId: null };
        emit();
        schedule();
      }
    },
    async confirmClassification(
      request: ResourceManagerIndexClassificationConfirmationRequest,
    ): Promise<ResourceManagerIndexClassificationConfirmationResult> {
      snapshot = {
        ...snapshot,
        confirmingRunId: request.run_id,
      };
      emit();
      try {
        const result = await runtime.confirmIndexClassification(request);
        authoritativeMutationEpoch += 1;
        const currentResult = snapshot.result;
        if (currentResult !== null) {
          const nextResult = {
            ...currentResult,
            activities: currentResult.activities.map((activity) =>
              activity.batch.batch_id === request.batch_id
                ? {
                    ...activity,
                    progress: {
                      ...activity.progress,
                      control: result.control,
                    },
                    run_progress: activity.run_progress.map((progress) =>
                      progress.run_id === request.run_id
                        ? result.progress
                        : progress,
                    ),
                  }
                : activity,
            ),
          };
          snapshot = {
            ...snapshot,
            result: nextResult,
          };
          fingerprint = resourceIndexActivityFingerprint(nextResult);
          emit();
        }
        try {
          await refresh(true);
        } catch {
          // The CAS result is authoritative. A later bounded refresh reconciles
          // the worker transition after it consumes the wake signal.
        }
        return result;
      } catch (cause) {
        try {
          await refresh(true);
        } catch {
          // The read path owns synchronization errors. The caller retains the
          // structured confirmation failure for an actionable message.
        }
        throw cause;
      } finally {
        snapshot = { ...snapshot, confirmingRunId: null };
        emit();
        schedule();
      }
    },
  };
}

export type ResourceIndexActivityStore = ReturnType<
  typeof createResourceIndexActivityStore
>;

const stores = new WeakMap<
  ResourceIndexActivityRuntimePort,
  Map<string, ResourceIndexActivityStore>
>();

function resourceIndexActivityScopeKey(
  workspaceId: string | null | undefined,
): string {
  const normalized = workspaceId?.trim();
  return normalized === undefined || normalized.length === 0
    ? "session:current"
    : `workspace:${normalized}`;
}

export function resourceIndexActivityStoreFor(
  runtime: ResourceIndexActivityRuntimePort,
  workspaceId: string | null | undefined,
): ResourceIndexActivityStore {
  let scopedStores = stores.get(runtime);
  if (scopedStores === undefined) {
    scopedStores = new Map();
    stores.set(runtime, scopedStores);
  }
  const scopeKey = resourceIndexActivityScopeKey(workspaceId);
  const existing = scopedStores.get(scopeKey);
  if (existing !== undefined) return existing;
  const store = createResourceIndexActivityStore(runtime);
  scopedStores.set(scopeKey, store);
  return store;
}
