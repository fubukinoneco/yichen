import { useEffect, useRef } from "react";
import { publishNotification } from "../../notifications/notification-center.js";
import {
  beichenRuntime,
  stableBeichenErrorCode,
} from "../../platform/beichen-runtime.js";
import {
  disableVisionControlForLostControlSession,
  disableVisionControlForRuntimeScopeChange,
  disableVisionControlForUnavailableTarget,
  loadVisionControlSettings,
  type VisionControlSettings,
  visionControlStorageKey,
} from "./settings.js";

const TARGET_HEALTH_INTERVAL_MS = 3_000;

export type VisionControlActivePoll = (
  settings: VisionControlSettings,
  targetId: string,
) => Promise<void>;

function selectedTargetId(settings: VisionControlSettings): string | null {
  return settings.captureObject === "window"
    ? settings.captureWindowId
    : settings.captureDisplayId;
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
      if (disableVisionControlForRuntimeScopeChange()) {
        void beichenRuntime
          .stopVisionSession()
          .catch(() => undefined);
      }
      return;
    }
    let timer: number | null = null;
    let targetHealthTimer: number | null = null;
    let validatingTarget = false;
    let polling = false;
    let generation = 0;
    const exitUnavailableTarget = () => {
      if (!disableVisionControlForUnavailableTarget()) return;
      void beichenRuntime.stopVisionSession().catch(() => undefined);
      publishNotification({
        source: "视觉模块",
        message: "捕捉目标已丢失，请重新开启视觉模块并选择目标",
        level: "warning",
        durationMs: 5_000,
      });
    };
    const exitLostControlSession = () => {
      if (!disableVisionControlForLostControlSession()) return;
      void beichenRuntime.stopVisionSession().catch(() => undefined);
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
      if (!settings.enabled) return;
      const targetId = selectedTargetId(settings);
      if (!targetId) {
        exitUnavailableTarget();
        return;
      }
      const validateTarget = async () => {
        if (validatingTarget) return;
        validatingTarget = true;
        const validationGeneration = generation;
        try {
          const current = loadVisionControlSettings();
          const currentTargetId = selectedTargetId(current);
          if (!current.enabled || !currentTargetId) return;
          await beichenRuntime.validateVisionControlTarget(
            current.captureObject,
            currentTargetId,
          );
          const session = await beichenRuntime.readVisionSession();
          if (validationGeneration !== generation) return;
          if (
            !session.enabled ||
            session.mode_name !== current.modeName ||
            session.resolution !== current.conversationResolution ||
            session.target_kind !== current.captureObject ||
            session.target_id !== currentTargetId
          ) {
            exitLostControlSession();
          }
        } catch (error: unknown) {
          if (
            validationGeneration === generation &&
            stableBeichenErrorCode(error, "beichen.runtime_unavailable") ===
            "beichen.vision_control_target_unavailable"
          ) {
            exitUnavailableTarget();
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
        const currentTargetId = selectedTargetId(current);
        if (
          polling ||
          !current.enabled ||
          !current.sentinelEnabled ||
          !currentTargetId
        ) {
          return;
        }
        polling = true;
        const pollGeneration = generation;
        void onActivePollRef
          .current(current, currentTargetId)
          .catch((error: unknown) => {
            if (
              pollGeneration === generation &&
              stableBeichenErrorCode(error, "beichen.runtime_unavailable") ===
              "beichen.vision_control_target_unavailable"
            ) {
              exitUnavailableTarget();
            }
          })
          .finally(() => {
            polling = false;
          });
      }, intervalMs);
    };
    startIfNeeded();
    const refresh = () => {
      generation += 1;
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
      stopTimer();
      window.removeEventListener("vision-control:changed", refresh);
      window.removeEventListener("storage", refreshFromStorage);
    };
  }, [ready]);
}
