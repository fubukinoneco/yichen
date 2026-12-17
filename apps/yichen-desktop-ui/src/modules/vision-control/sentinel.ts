import { useEffect, useRef } from "react";
import { publishNotification } from "../../notifications/notification-center.js";
import {
  beichenRuntime,
  stableBeichenErrorCode,
} from "../../platform/beichen-runtime.js";
import {
  acceptVisionInputStatus,
  clearVisionInputStatus,
  visionInputStatusRevision,
} from "./input-authorization.js";
import {
  disableVisionControlForLostControlSession,
  disableVisionControlForRuntimeScopeChange,
  disableVisionControlForUnavailableTarget,
  loadVisionControlSettings,
  type VisionControlSettings,
  visionControlStorageKey,
} from "./settings.js";

const TARGET_HEALTH_INTERVAL_MS = 3_000;
const TARGET_HEALTH_WARNING_MS = 60_000;

export type VisionControlActivePoll = (
  settings: VisionControlSettings,
  targetId: string,
  observationId: string,
) => void;

function selectedTargetId(settings: VisionControlSettings): string | null {
  return settings.captureObject === "window"
    ? settings.captureWindowId
    : settings.captureDisplayId;
}

export async function stopUnavailableVisionObservation(
  observationId: string | null,
  isCurrent: () => boolean,
): Promise<void> {
  if (!isCurrent()) return;
  if (observationId !== null) {
    const remaining = await beichenRuntime.stopVisionSession(observationId);
    if (remaining.enabled || !isCurrent()) return;
  }
  if (!disableVisionControlForUnavailableTarget()) return;
  publishNotification({
    source: "视觉模块",
    message: "捕捉目标已丢失，请重新开启视觉模块并选择目标",
    level: "warning",
    durationMs: 5_000,
  });
}

/**
 * Validates the selected OS target and schedules active visual polling.
 *
 * The timer intentionally lives in the vision-control module instead of the
 * desktop controller so the controller stays free of periodic loops. It only
 * starts after the private systems are ready.
 */
export function useVisionControlSentinel(
  ready: boolean,
  onActivePoll: VisionControlActivePoll,
): void {
  const onActivePollRef = useRef(onActivePoll);
  onActivePollRef.current = onActivePoll;
  useEffect(() => {
    if (!ready) {
      clearVisionInputStatus();
      if (disableVisionControlForRuntimeScopeChange()) {
        void beichenRuntime.stopVisionSession().catch(() => undefined);
      }
      return;
    }
    let timer: number | null = null;
    let targetHealthTimer: number | null = null;
    let validatingTarget = false;
    let generation = 0;
    let observationId: string | null = null;
    let lastHealthWarning = -Infinity;
    const warnHealthUnconfirmed = () => {
      if (
        !loadVisionControlSettings().sentinelEnabled ||
        Date.now() - lastHealthWarning < TARGET_HEALTH_WARNING_MS
      )
        return;
      lastHealthWarning = Date.now();
      publishNotification({
        source: "视觉模块",
        message: "暂时无法确认捕捉目标，未发起新的视觉轮询",
        level: "warning",
        durationMs: 5_000,
      });
    };
    const exitLostControlSession = () => {
      if (!disableVisionControlForLostControlSession()) return;
      publishNotification({
        source: "视觉模块",
        message: "视觉会话已结束，请重新开启视觉模块",
        level: "warning",
        durationMs: 5_000,
      });
    };
    const stopTimer = () => {
      if (timer !== null) {
        window.clearInterval(timer);
        timer = null;
      }
      if (targetHealthTimer !== null) {
        window.clearInterval(targetHealthTimer);
        targetHealthTimer = null;
      }
    };
    const startIfNeeded = () => {
      const settings = loadVisionControlSettings();
      if (!settings.enabled) {
        clearVisionInputStatus();
        return;
      }
      const targetId = selectedTargetId(settings);
      if (!targetId) {
        void stopUnavailableVisionObservation(null, () => true);
        return;
      }
      const isTargetCurrent = (current: VisionControlSettings) =>
        current.enabled &&
        selectedTargetId(current) === targetId &&
        current.captureObject === settings.captureObject &&
        current.modeName === settings.modeName &&
        current.conversationResolution === settings.conversationResolution;
      const validateTarget = async () => {
        if (validatingTarget) return;
        validatingTarget = true;
        const validationGeneration = generation;
        const inputStatusRevision = visionInputStatusRevision();
        const isCurrent = () =>
          validationGeneration === generation &&
          isTargetCurrent(loadVisionControlSettings());
        let checkedObservationId: string | null = null;
        try {
          if (!isCurrent()) return;
          const session = await beichenRuntime.readVisionSession();
          if (!isCurrent()) return;
          if (
            !session.enabled ||
            session.mode_name !== settings.modeName ||
            session.resolution !== settings.conversationResolution ||
            session.target_kind !== settings.captureObject ||
            session.target_id !== targetId ||
            !session.observation_id
          ) {
            observationId = null;
            exitLostControlSession();
            return;
          }
          checkedObservationId = session.observation_id;
          if (observationId !== checkedObservationId) observationId = null;
          await beichenRuntime.validateVisionControlTarget(
            settings.captureObject,
            targetId,
          );
          if (!isCurrent()) return;
          observationId = checkedObservationId;
          acceptVisionInputStatus(inputStatusRevision, session);
        } catch (error: unknown) {
          if (!isCurrent()) return;
          observationId = null;
          acceptVisionInputStatus(inputStatusRevision, null);
          if (
            checkedObservationId !== null &&
            stableBeichenErrorCode(error, "beichen.runtime_unavailable") ===
              "beichen.vision_control_target_unavailable"
          ) {
            await stopUnavailableVisionObservation(
              checkedObservationId,
              isCurrent,
            ).catch(() => {
              if (isCurrent()) warnHealthUnconfirmed();
            });
          } else {
            warnHealthUnconfirmed();
          }
        } finally {
          validatingTarget = false;
        }
      };
      void validateTarget();
      targetHealthTimer = window.setInterval(
        () => void validateTarget(),
        TARGET_HEALTH_INTERVAL_MS,
      );
      if (!settings.sentinelEnabled) return;
      const intervalMs = Math.max(5, settings.sentinelIntervalSeconds) * 1000;
      timer = window.setInterval(() => {
        const current = loadVisionControlSettings();
        if (
          observationId === null ||
          !current.sentinelEnabled ||
          !isTargetCurrent(current)
        )
          return;
        // The lifecycle owns the unresolved slot, including after an IPC timeout.
        onActivePollRef.current(current, targetId, observationId);
      }, intervalMs);
    };
    startIfNeeded();
    const refresh = () => {
      generation += 1;
      observationId = null;
      stopTimer();
      startIfNeeded();
    };
    const refreshFromStorage = (event: StorageEvent) => {
      if (event.key === visionControlStorageKey) refresh();
    };
    window.addEventListener("vision-control:changed", refresh);
    window.addEventListener("storage", refreshFromStorage);
    return () => {
      generation += 1;
      clearVisionInputStatus();
      stopTimer();
      window.removeEventListener("vision-control:changed", refresh);
      window.removeEventListener("storage", refreshFromStorage);
    };
  }, [ready]);
}
