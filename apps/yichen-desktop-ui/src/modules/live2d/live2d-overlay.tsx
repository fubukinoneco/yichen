import { Move, Power, RotateCw } from "lucide-react";
import {
  type MouseEvent as ReactMouseEvent,
  type PointerEvent as ReactPointerEvent,
  useCallback,
  useEffect,
  useRef,
  useState,
} from "react";
import { effectAttributes } from "../../design/effects.js";
import { managedAvatarPackageId } from "../ai-avatar/model-library.js";
import {
  announceLive2dReady,
  type Live2dSurfaceRuntimeIdentity,
  listenLive2dControl,
  listenLive2dSettings,
  reportLive2dOverlayStatus,
  requestAiAvatarWindowClose,
  setLive2dBubblesEditing,
  setLive2dWindowInputRegion,
  startLive2dWindowDrag,
} from "../../platform/live2d-runtime.js";
import type {
  Live2dActivityCue,
  Live2dActivityPhase,
  Live2dControl,
  Live2dControlMessage,
  Live2dSettings,
} from "./contracts.js";
import { LIVE2D_WINDOW_INPUT_REGION } from "./input-region.js";
import { Live2dRuntime } from "./live2d-runtime.js";
import { INSTALLED_HIYORI_MODEL_ID, isInstalledHiyoriEntry } from "./model-catalog.js";
import {
  acceptLive2dControlMessage,
  emptyLive2dControlCursor,
} from "./projection-state.js";
import { defaultLive2dSettings } from "./settings.js";
import "./live2d.css";

type ActivityStatus = Readonly<{
  phase: Live2dActivityPhase;
  text: string;
}>;

function messageText(error: unknown): string {
  return error instanceof Error ? error.message : "live2d.model_load_failed";
}

function live2dRuntimeIdentity(
  settings: Live2dSettings,
): Live2dSurfaceRuntimeIdentity | null {
  return settings.runtimeSessionOwner === null ||
    settings.runtimeSessionOwner.length === 0 ||
    !Number.isSafeInteger(settings.runtimeGeneration) ||
    settings.runtimeGeneration <= 0
    ? null
    : {
        sessionOwner: settings.runtimeSessionOwner,
        generation: settings.runtimeGeneration,
      };
}

function reportOverlayFailure(
  error: unknown,
  fallback = "live2d.overlay_operation_failed",
  settings?: Live2dSettings,
): void {
  void reportLive2dOverlayStatus({
    status: "failed",
    message: error instanceof Error ? error.message : fallback,
    ...(settings?.runtimeSessionOwner === null ||
    settings?.runtimeSessionOwner === undefined ||
    settings.runtimeGeneration <= 0
      ? {}
      : {
          sessionOwner: settings.runtimeSessionOwner,
          generation: settings.runtimeGeneration,
        }),
  }).catch((reason: unknown) => {
    console.error("[YICHEN-LIVE2D-STATUS-REPORT-FAILED]", reason);
  });
}

export function Live2dOverlay() {
  const host = useRef<HTMLDivElement>(null);
  const runtime = useRef<Live2dRuntime | null>(null);
  const runtimeMounted = useRef(false);
  const fatalCloseRequested = useRef(false);
  const settingsRef = useRef(defaultLive2dSettings);
  const latestReply = useRef<Extract<Live2dControl, { kind: "reply" }> | null>(
    null,
  );
  const latestActivityStatus = useRef<ActivityStatus | null>(null);
  const lastPerformedPhase = useRef<Live2dActivityPhase | null>(null);
  const pendingManualCue = useRef<Live2dActivityCue | null>(null);
  const controlCursor = useRef(emptyLive2dControlCursor);
  const lastReadyHandshake = useRef("");
  const [settings, setSettings] = useState(settingsRef.current);
  const [loadAttempt, setLoadAttempt] = useState(0);
  const [status, setStatus] = useState<"loading" | "ready" | "failed">(
    "loading",
  );
  const [error, setError] = useState("");
  const [contextMenu, setContextMenu] = useState<{
    x: number;
    y: number;
  } | null>(null);
  const renderEnabled = settings.enabled;
  const renderIdleMotion = settings.idleMotion;
  const renderModelId = settings.modelId;
  const renderModelPath = settings.runtimeModelPath;
  const modelName = renderModelId === INSTALLED_HIYORI_MODEL_ID &&
    isInstalledHiyoriEntry(renderModelPath ?? "")
    ? "桃濑日和"
    : managedAvatarPackageId(renderModelId) ?? "模型";

  const reportReady = useCallback((renderedSettings: Live2dSettings) => {
    if (
      renderedSettings.runtimeSessionOwner === null ||
      renderedSettings.runtimeGeneration <= 0
    ) {
      return;
    }
    const handshake = `${renderedSettings.runtimeSessionOwner}:${renderedSettings.runtimeGeneration}`;
    if (lastReadyHandshake.current === handshake) return;
    lastReadyHandshake.current = handshake;
    void reportLive2dOverlayStatus({
      status: "ready",
      sessionOwner: renderedSettings.runtimeSessionOwner,
      generation: renderedSettings.runtimeGeneration,
    }).catch((reason: unknown) => {
      lastReadyHandshake.current = "";
      console.error("[YICHEN-LIVE2D-STATUS-REPORT-FAILED]", reason);
    });
  }, []);

  useEffect(() => {
    document.documentElement.dataset.yichenSurface = "live2d";
    document.title = "易辰 AI 形象";
    return () => {
      delete document.documentElement.dataset.yichenSurface;
    };
  }, []);

  useEffect(() => {
    if (!renderEnabled) return;
    let disposed = false;
    void loadAttempt;
    void renderIdleMotion;
    void renderModelId;
    void renderModelPath;
    const instance = new Live2dRuntime({
      onFatalError: (reason, identity) => {
        if (disposed) return;
        runtimeMounted.current = false;
        setError(
          reason instanceof Error ? reason.message : "live2d.runtime_lost",
        );
        setStatus("failed");
        reportOverlayFailure(reason, "live2d.runtime_lost", {
          ...settingsRef.current,
          runtimeSessionOwner: identity.sessionOwner,
          runtimeGeneration: identity.generation,
        });
      },
    });
    runtime.current = instance;
    setStatus("loading");
    setError("");
    if (host.current !== null) {
      void instance
        .mount(host.current, settingsRef.current)
        .then(() => {
          if (disposed) return;
          instance.setPresentationActive(!document.hidden);
          runtimeMounted.current = true;
          setStatus("ready");
          reportReady(settingsRef.current);
          void (async () => {
            const currentReply = latestReply.current;
            if (currentReply !== null) {
              await instance.respond(currentReply.text, currentReply.animate);
            }
            const currentStatus = latestActivityStatus.current;
            if (currentStatus !== null) {
              lastPerformedPhase.current = currentStatus.phase;
              await instance.performCue(currentStatus.phase);
            }
            const cue = pendingManualCue.current;
            pendingManualCue.current = null;
            if (cue !== null) await instance.performCue(cue);
          })().catch((reason: unknown) =>
            reportOverlayFailure(reason, "live2d.replay_failed"),
          );
        })
        .catch((reason: unknown) => {
          if (disposed) return;
          setError(messageText(reason));
          setStatus("failed");
          reportOverlayFailure(
            reason,
            "live2d.model_load_failed",
            settingsRef.current,
          );
          if (!fatalCloseRequested.current) {
            fatalCloseRequested.current = true;
            const identity = live2dRuntimeIdentity(settingsRef.current);
            if (identity === null) {
              reportOverlayFailure(
                new Error("ai_avatar.close_identity_unavailable"),
                "ai_avatar.close_after_model_load_failed",
              );
            } else {
              void requestAiAvatarWindowClose(identity).catch(
                (closeReason: unknown) =>
                  reportOverlayFailure(
                    closeReason,
                    "ai_avatar.close_after_model_load_failed",
                  ),
              );
            }
          }
        });
    }
    return () => {
      disposed = true;
      runtimeMounted.current = false;
      if (runtime.current === instance) runtime.current = null;
      instance.destroy();
    };
  }, [
    loadAttempt,
    renderEnabled,
    renderIdleMotion,
    renderModelId,
    renderModelPath,
    reportReady,
  ]);

  useEffect(() => {
    runtime.current?.applySettings(settings);
  }, [settings]);

  useEffect(() => {
    if (
      !runtimeMounted.current ||
      settings.runtimeSessionOwner === null ||
      settings.runtimeGeneration <= 0
    ) {
      return;
    }
    try {
      if (runtime.current?.renderOnce() === true) reportReady(settings);
    } catch (reason) {
      reportOverlayFailure(reason, "live2d.first_frame_failed", settings);
    }
  }, [reportReady, settings]);

  useEffect(() => {
    const syncPresentation = () => {
      runtime.current?.setPresentationActive(!document.hidden);
    };
    document.addEventListener("visibilitychange", syncPresentation);
    return () => {
      document.removeEventListener("visibilitychange", syncPresentation);
    };
  }, []);

  useEffect(() => {
    if (
      settings.runtimeSessionOwner === null ||
      settings.runtimeGeneration <= 0
    ) {
      return;
    }
    let disposed = false;
    let frame = 0;
    const identity = {
      sessionOwner: settings.runtimeSessionOwner,
      generation: settings.runtimeGeneration,
    };
    const syncInputRegion = () => {
      if (disposed) return;
      void setLive2dWindowInputRegion(
        identity,
        LIVE2D_WINDOW_INPUT_REGION,
      ).catch((reason: unknown) => {
        if (!disposed) {
          reportOverlayFailure(reason, "live2d.input_region_failed");
        }
      });
    };
    const scheduleSync = () => {
      if (frame !== 0) cancelAnimationFrame(frame);
      frame = requestAnimationFrame(() => {
        frame = 0;
        syncInputRegion();
      });
    };
    syncInputRegion();
    window.addEventListener("resize", scheduleSync);
    return () => {
      disposed = true;
      window.removeEventListener("resize", scheduleSync);
      if (frame !== 0) cancelAnimationFrame(frame);
    };
  }, [
    settings.runtimeGeneration,
    settings.runtimeSessionOwner,
  ]);

  useEffect(() => {
    if (contextMenu === null) return;
    const closeMenu = () => setContextMenu(null);
    const handleEscape = (event: KeyboardEvent) => {
      if (event.key === "Escape") closeMenu();
    };
    window.addEventListener("blur", closeMenu);
    window.addEventListener("keydown", handleEscape);
    return () => {
      window.removeEventListener("blur", closeMenu);
      window.removeEventListener("keydown", handleEscape);
    };
  }, [contextMenu]);

  useEffect(() => {
    let disposed = false;
    const unlisteners: Array<() => void> = [];
    let readyConfirmed = false;
    const readyTimers: number[] = [];
    const receive = (message: Live2dControlMessage) => {
      const accepted = acceptLive2dControlMessage(
        controlCursor.current,
        message,
      );
      controlCursor.current = accepted.cursor;
      if (accepted.control === null) return;
      const control = accepted.control;
      const instance = runtime.current;
      if (control.kind === "reply") {
        latestReply.current = control;
        if (runtimeMounted.current) {
          void instance
            ?.respond(control.text, control.animate)
            .catch((reason: unknown) => reportOverlayFailure(reason));
        }
      } else if (control.kind === "status") {
        const nextStatus =
          control.phase === null || control.text === null
            ? null
            : { phase: control.phase, text: control.text };
        latestActivityStatus.current = nextStatus;
        if (runtimeMounted.current) {
          if (nextStatus === null) {
            lastPerformedPhase.current = null;
            void instance
              ?.clearActivityCue()
              .catch((reason: unknown) => reportOverlayFailure(reason));
          } else if (lastPerformedPhase.current !== nextStatus.phase) {
            lastPerformedPhase.current = nextStatus.phase;
            void instance
              ?.performCue(nextStatus.phase)
              .catch((reason: unknown) => reportOverlayFailure(reason));
          }
        }
      } else if (control.kind === "motion") {
        void instance
          ?.play(control.group, control.index)
          .catch((reason: unknown) => reportOverlayFailure(reason));
      } else if (control.kind === "cue") {
        if (runtimeMounted.current)
          void instance
            ?.performCue(control.cue)
            .catch((reason: unknown) => reportOverlayFailure(reason));
        else pendingManualCue.current = control.cue;
      } else if (control.kind === "fixedMouth") {
        instance?.setFixedMouth(control.open);
      }
    };
    const register = (promise: Promise<() => void>) =>
      promise.then((remove) => {
        if (disposed) remove();
        else unlisteners.push(remove);
      });
    void Promise.all([
      register(
        listenLive2dSettings((next) => {
          // Native ready can replay the shared bubble snapshot between applies.
          if (next.enabled && next.runtimeModelPath === null) return;
          settingsRef.current = next;
          setSettings(next);
        }),
      ),
      register(listenLive2dControl(receive)),
    ])
      .then(() => {
        if (!disposed) {
          const announceReady = (reportFailure = false) => {
            if (disposed) return;
            void announceLive2dReady()
              .then(() => {
                readyConfirmed = true;
              })
              .catch((reason: unknown) => {
                if (reportFailure && !readyConfirmed) {
                  reportOverlayFailure(reason, "live2d.ready_delivery_failed");
                }
              });
          };
          announceReady();
          readyTimers.push(window.setTimeout(announceReady, 250));
          readyTimers.push(window.setTimeout(() => announceReady(true), 1_000));
        }
      })
      .catch((reason: unknown) =>
        reportOverlayFailure(reason, "live2d.listener_failed"),
      );
    return () => {
      disposed = true;
      for (const remove of unlisteners) remove();
      for (const timer of readyTimers) clearTimeout(timer);
    };
  }, []);

  const close = () => {
    const identity = live2dRuntimeIdentity(settingsRef.current);
    if (identity === null) {
      reportOverlayFailure(
        new Error("ai_avatar.close_identity_unavailable"),
        "ai_avatar.close_request_failed",
      );
      return;
    }
    void requestAiAvatarWindowClose(identity).catch((reason: unknown) =>
      reportOverlayFailure(reason, "ai_avatar.close_request_failed"),
    );
  };

  function hitsModel(
    target: EventTarget | null,
    clientX: number,
    clientY: number,
  ): boolean {
    return (
      target instanceof Element &&
      target.closest(".live2d-canvas") !== null &&
      runtime.current?.isModelHit(clientX, clientY) === true
    );
  }

  function updateModelCursor(event: ReactPointerEvent<HTMLElement>) {
    if (host.current !== null) {
      host.current.dataset.modelHit = String(
        hitsModel(event.target, event.clientX, event.clientY),
      );
    }
  }

  function modelPointerDown(event: ReactPointerEvent<HTMLElement>) {
    if (event.button === 0) setContextMenu(null);
    if (
      event.button !== 0 ||
      !hitsModel(event.target, event.clientX, event.clientY)
    ) {
      return;
    }
    event.preventDefault();
    const sessionOwner = settings.runtimeSessionOwner;
    if (sessionOwner === null || settings.runtimeGeneration <= 0) return;
    void startLive2dWindowDrag({
      sessionOwner,
      generation: settings.runtimeGeneration,
    }).catch((reason: unknown) =>
      reportOverlayFailure(reason, undefined, settings),
    );
  }

  function openModelMenu(event: ReactMouseEvent<HTMLElement>) {
    event.preventDefault();
    if (!hitsModel(event.target, event.clientX, event.clientY)) {
      setContextMenu(null);
      return;
    }
    setContextMenu({
      x: Math.max(8, Math.min(event.clientX, window.innerWidth - 148)),
      y: Math.max(8, Math.min(event.clientY, window.innerHeight - 156)),
    });
  }

  return (
    <main
      className="live2d-window"
      aria-label={`Live2D ${modelName}`}
      onPointerDown={modelPointerDown}
      onPointerMove={updateModelCursor}
      onPointerLeave={() => {
        if (host.current !== null) delete host.current.dataset.modelHit;
      }}
      onContextMenu={openModelMenu}
    >
      <div ref={host} className="live2d-canvas" />
      {renderEnabled && status === "loading" ? (
        <div className="live2d-load-state" role="status">
          正在加载{modelName}
        </div>
      ) : null}
      {renderEnabled && status === "failed" ? (
        <div
          className="live2d-load-state live2d-load-state--error"
          role="alert"
        >
          <span>模型加载失败</span>
          <small>{error}</small>
          <button
            type="button"
            aria-label="重新加载 Live2D"
            title="重新加载"
            onClick={() => setLoadAttempt((value) => value + 1)}
            {...effectAttributes("press_feedback")}
          >
            <RotateCw size={16} />
          </button>
        </div>
      ) : null}
      {contextMenu === null ? null : (
        <div
          className="live2d-context-menu"
          role="menu"
          aria-label="Live2D 形象菜单"
          style={{ left: contextMenu.x, top: contextMenu.y }}
          onPointerDown={(event) => event.stopPropagation()}
          onContextMenu={(event) => event.preventDefault()}
        >
          <button
            type="button"
            role="menuitem"
            onClick={() => {
              setContextMenu(null);
              void setLive2dBubblesEditing(true).catch(reportOverlayFailure);
            }}
            {...effectAttributes("press_feedback")}
          >
            <Move size={15} aria-hidden="true" />
            调节气泡
          </button>
          <button
            type="button"
            role="menuitem"
            onClick={() => {
              setContextMenu(null);
              setLoadAttempt((value) => value + 1);
            }}
            {...effectAttributes("press_feedback")}
          >
            <RotateCw size={15} aria-hidden="true" />
            重新加载模型（热重载）
          </button>
          <button
            type="button"
            role="menuitem"
            onClick={close}
            {...effectAttributes("press_feedback")}
          >
            <Power size={15} aria-hidden="true" />
            关闭模型
          </button>
        </div>
      )}
    </main>
  );
}
