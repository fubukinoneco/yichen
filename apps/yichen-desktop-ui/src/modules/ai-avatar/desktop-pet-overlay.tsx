import { Move, Power, RotateCw } from "lucide-react";
import {
  type MouseEvent as ReactMouseEvent,
  useEffect,
  useRef,
  useState,
} from "react";
import { effectAttributes } from "../../design/effects.js";
import {
  listenDesktopPetSurfaceAction,
  publishDesktopPetSurfaceState,
} from "../../platform/desktop-pet-surface-runtime.js";
import { createDesktopPetWindowPort } from "../../platform/desktop-pet-window-port.js";
import {
  announceLive2dReady,
  reportLive2dOverlayStatus,
  setLive2dBubblesEditing,
  setLive2dWindowInputRegion,
} from "../../platform/live2d-runtime.js";
import { reportDesktopPetError } from "./desktop-pet-diagnostics.js";
import { DesktopPetRuntime } from "./desktop-pet-runtime.js";
import {
  type DesktopPetSurfaceState,
  desktopPetSurfaceRuntimeKey,
  shouldAcceptDesktopPetSurfaceAction,
} from "./desktop-pet-surface-contract.js";
import "./desktop-pet.css";

type DesktopPetOverlayProps = Readonly<{
  state: DesktopPetSurfaceState;
  onClose?: () => void;
}>;

function errorMessage(error: unknown): string {
  if (error instanceof Error && error.message !== "") return error.message;
  if (typeof error === "string" && error !== "") return error;
  return `desktop_pet.runtime_operation_failed:${String(error)}`;
}

function reportFailure(
  error: unknown,
  state?: Pick<DesktopPetSurfaceState, "sessionOwner" | "generation">,
): void {
  void reportLive2dOverlayStatus({
    status: "failed",
    message: errorMessage(error),
    ...(state === undefined
      ? {}
      : {
          sessionOwner: state.sessionOwner,
          generation: state.generation,
        }),
  }).catch((deliveryError: unknown) =>
    reportDesktopPetError("status-delivery", deliveryError),
  );
}

export function DesktopPetOverlay({ state, onClose }: DesktopPetOverlayProps) {
  const host = useRef<HTMLDivElement>(null);
  const runtime = useRef<DesktopPetRuntime | null>(null);
  const scheduleInputRegion = useRef<() => void>(() => undefined);
  const lastAction = useRef({
    sessionOwner: state.sessionOwner,
    generation: state.generation,
    sequence: 0,
  });
  const [loadAttempt, setLoadAttempt] = useState(0);
  const [status, setStatus] = useState<"loading" | "ready" | "failed">(
    "loading",
  );
  const [error, setError] = useState("");
  const [contextMenu, setContextMenu] = useState<{
    x: number;
    y: number;
  } | null>(null);
  const latestState = useRef(state);
  latestState.current = state;
  const surfaceRuntimeKey = desktopPetSurfaceRuntimeKey(state);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;

  useEffect(() => {
    document.documentElement.dataset.yichenSurface = "desktop-pet";
    document.title = "易辰桌宠";
    return () => {
      delete document.documentElement.dataset.yichenSurface;
    };
  }, []);

  useEffect(() => {
    let disposed = false;
    void loadAttempt;
    void surfaceRuntimeKey;
    const mountedState = latestState.current;
    const instance = new DesktopPetRuntime(
      createDesktopPetWindowPort({
        sessionOwner: mountedState.sessionOwner,
        generation: mountedState.generation,
      }),
      {
        packBaseUrl: mountedState.packBaseUrl,
        onError: (reason) => {
          reportDesktopPetError("runtime", reason);
        },
        onRuntimeLost: (reason) => {
          reportDesktopPetError("runtime-fatal", reason);
          if (!disposed) reportFailure(reason, mountedState);
        },
        onInputBoundsChanged: () => scheduleInputRegion.current(),
      },
    );
    runtime.current = instance;
    setStatus("loading");
    setError("");
    const mountHost = host.current;
    if (mountHost !== null) {
      void instance
        .mount(mountHost, mountedState.settings)
        .then(() => {
          if (disposed) return;
          instance.setPresentationActive(
            document.visibilityState === "visible",
          );
          setStatus("ready");
          void reportLive2dOverlayStatus({
            status: "ready",
            sessionOwner: mountedState.sessionOwner,
            generation: mountedState.generation,
          }).catch((deliveryError: unknown) =>
            reportDesktopPetError("ready-delivery", deliveryError),
          );
        })
        .catch((reason: unknown) => {
          if (disposed) return;
          if (runtime.current === instance) runtime.current = null;
          instance.forceStop();
          setError(errorMessage(reason));
          setStatus("failed");
          reportFailure(reason, mountedState);
          onCloseRef.current?.();
        });
    } else {
      runtime.current = null;
      instance.forceStop();
      const reason = new Error("desktop_pet.host_mount_unavailable");
      setError(reason.message);
      setStatus("failed");
      reportFailure(reason, mountedState);
      onCloseRef.current?.();
    }
    return () => {
      disposed = true;
      if (runtime.current === instance) runtime.current = null;
      instance.forceStop();
    };
  }, [loadAttempt, surfaceRuntimeKey]);

  useEffect(() => {
    runtime.current?.applySettings(state.settings);
  }, [state.settings]);

  useEffect(() => {
    const syncPresentation = () => {
      runtime.current?.setPresentationActive(
        document.visibilityState === "visible",
      );
    };
    syncPresentation();
    document.addEventListener("visibilitychange", syncPresentation);
    return () => {
      document.removeEventListener("visibilitychange", syncPresentation);
    };
  }, []);

  useEffect(() => {
    let disposed = false;
    let unlisten: () => void = () => undefined;
    void listenDesktopPetSurfaceAction((action) => {
      const cursor = lastAction.current;
      if (
        !shouldAcceptDesktopPetSurfaceAction(
          latestState.current,
          cursor,
          action,
        )
      ) {
        return;
      }
      lastAction.current = {
        sessionOwner: action.sessionOwner,
        generation: action.generation,
        sequence: action.sequence,
      };
      runtime.current?.perform(action.cue);
    })
      .then((remove) => {
        if (disposed) remove();
        else {
          unlisten = remove;
          void announceLive2dReady().catch((error: unknown) =>
            reportFailure(error, latestState.current),
          );
        }
      })
      .catch((error: unknown) => reportFailure(error, latestState.current));
    return () => {
      disposed = true;
      unlisten();
    };
  }, []);

  useEffect(() => {
    let disposed = false;
    let frame = 0;
    const inputIdentity = {
      sessionOwner: state.sessionOwner,
      generation: state.generation,
    };
    const syncInputRegion = () => {
      if (disposed) return;
      const canvas = host.current?.querySelector<HTMLCanvasElement>(
        ".desktop-pet-canvas",
      );
      const visible =
        contextMenu !== null || status !== "ready" || canvas == null
          ? {
              x: 0,
              y: 0,
              width: Math.max(1, window.innerWidth),
              height: Math.max(1, window.innerHeight),
            }
          : (() => {
              const bounds = canvas.getBoundingClientRect();
              const opaque = runtime.current?.inputBounds();
              if (opaque === null || opaque === undefined) {
                return {
                  x: Math.max(0, Math.floor(bounds.left)),
                  y: Math.max(0, Math.floor(bounds.top)),
                  width: Math.max(1, Math.ceil(bounds.width)),
                  height: Math.max(1, Math.ceil(bounds.height)),
                };
              }
              const scaleX = bounds.width / Math.max(1, canvas.width);
              const scaleY = bounds.height / Math.max(1, canvas.height);
              const padding = 2;
              const left = Math.max(
                0,
                Math.floor(bounds.left + opaque.x * scaleX - padding),
              );
              const top = Math.max(
                0,
                Math.floor(bounds.top + opaque.y * scaleY - padding),
              );
              const right = Math.min(
                window.innerWidth,
                Math.ceil(
                  bounds.left + (opaque.x + opaque.width) * scaleX + padding,
                ),
              );
              const bottom = Math.min(
                window.innerHeight,
                Math.ceil(
                  bounds.top + (opaque.y + opaque.height) * scaleY + padding,
                ),
              );
              return {
                x: left,
                y: top,
                width: Math.max(1, right - left),
                height: Math.max(1, bottom - top),
              };
            })();
      void setLive2dWindowInputRegion(inputIdentity, {
        surface_width: Math.max(1, Math.round(window.innerWidth)),
        surface_height: Math.max(1, Math.round(window.innerHeight)),
        visible_rects: [visible],
      }).catch((reason: unknown) => {
        if (!disposed) reportFailure(reason, inputIdentity);
      });
    };
    const schedule = () => {
      if (frame !== 0) cancelAnimationFrame(frame);
      frame = requestAnimationFrame(() => {
        frame = 0;
        syncInputRegion();
      });
    };
    scheduleInputRegion.current = schedule;
    const observer = new ResizeObserver(schedule);
    if (host.current !== null) observer.observe(host.current);
    const canvas = host.current?.querySelector(".desktop-pet-canvas");
    if (canvas !== null && canvas !== undefined) observer.observe(canvas);
    schedule();
    window.addEventListener("resize", schedule);
    return () => {
      disposed = true;
      observer.disconnect();
      window.removeEventListener("resize", schedule);
      if (frame !== 0) cancelAnimationFrame(frame);
      scheduleInputRegion.current = () => undefined;
    };
  }, [contextMenu, state.generation, state.sessionOwner, status]);

  useEffect(() => {
    if (contextMenu === null) return;
    const dismiss = () => setContextMenu(null);
    const handleEscape = (event: KeyboardEvent) => {
      if (event.key === "Escape") dismiss();
    };
    window.addEventListener("blur", dismiss);
    window.addEventListener("keydown", handleEscape);
    return () => {
      window.removeEventListener("blur", dismiss);
      window.removeEventListener("keydown", handleEscape);
    };
  }, [contextMenu]);

  function openMenu(event: ReactMouseEvent<HTMLElement>) {
    event.preventDefault();
    if (runtime.current?.isModelHit(event.clientX, event.clientY) !== true) {
      setContextMenu(null);
      return;
    }
    setContextMenu({
      x: Math.max(8, Math.min(event.clientX, window.innerWidth - 148)),
      y: Math.max(8, Math.min(event.clientY, window.innerHeight - 156)),
    });
  }

  const close = () => {
    setContextMenu(null);
    runtime.current?.forceStop();
    if (onCloseRef.current !== undefined) onCloseRef.current();
    else reportFailure(new Error("desktop_pet.close_request_unavailable"));
  };

  return (
    <main
      className="desktop-pet-window"
      aria-label="桌宠 小辰"
      onContextMenu={openMenu}
    >
      <div ref={host} className="desktop-pet-host" />
      {status === "loading" ? (
        <div className="desktop-pet-load-state" role="status">
          正在加载小辰
        </div>
      ) : null}
      {status === "failed" ? (
        <div
          className="desktop-pet-load-state desktop-pet-load-state--error"
          role="alert"
        >
          <span>桌宠加载失败</span>
          <small>{error}</small>
          <button
            type="button"
            aria-label="重新加载桌宠"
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
          className="desktop-pet-context-menu"
          role="menu"
          aria-label="桌宠菜单"
          style={{ left: contextMenu.x, top: contextMenu.y }}
          onPointerDown={(event) => event.stopPropagation()}
          onContextMenu={(event) => event.preventDefault()}
        >
          <button
            type="button"
            role="menuitem"
            onClick={() => {
              setContextMenu(null);
              void setLive2dBubblesEditing(true).catch(reportFailure);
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
            重新加载桌宠（热重载）
          </button>
          <button
            type="button"
            role="menuitem"
            onClick={close}
            {...effectAttributes("press_feedback")}
          >
            <Power size={15} aria-hidden="true" />
            关闭桌宠
          </button>
        </div>
      )}
    </main>
  );
}

export async function stopDesktopPetSurface(
  state: DesktopPetSurfaceState,
): Promise<void> {
  await publishDesktopPetSurfaceState({ ...state, active: false });
}
