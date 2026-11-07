import { Check, Move, X } from "lucide-react";
import {
  type CSSProperties,
  type MouseEvent as ReactMouseEvent,
  type PointerEvent as ReactPointerEvent,
  useEffect,
  useRef,
  useState,
} from "react";
import { effectAttributes } from "../../design/effects.js";
import {
  announceLive2dReady,
  type Live2dBubbleSurface as BubbleSurface,
  captureLive2dBubbleLayout,
  captureLive2dSurfaceGeometry,
  hideLive2dSurface,
  listenLive2dBubblesEditing,
  listenLive2dControl,
  listenLive2dSettings,
  reportLive2dBubbleLayoutDraft,
  reportLive2dOverlayStatus,
  setLive2dBubblesEditing,
  setLive2dSurfaceGeometry,
  startLive2dWindowDrag,
} from "../../platform/live2d-runtime.js";
import {
  type Live2dBubbleResizeEdge as ResizeEdge,
  resizeLive2dBubbleGeometry,
} from "./bubble-geometry.js";
import type {
  Live2dActivityPhase,
  Live2dBubbleGeometry,
  Live2dSettings,
} from "./contracts.js";
import {
  acceptLive2dControlMessage,
  emptyLive2dControlCursor,
} from "./projection-state.js";
import { createLive2dReplyExpiryController } from "./reply-coalescing.js";
import { defaultLive2dSettings } from "./settings.js";
import "./live2d.css";

type ResizeGesture = Readonly<{
  pointerId: number;
  edge: ResizeEdge;
  screenX: number;
  screenY: number;
  pixelRatio: number;
  geometry: Live2dBubbleGeometry;
}>;

const resizeEdges: ReadonlyArray<ResizeEdge> = [
  "north",
  "northEast",
  "east",
  "southEast",
  "south",
  "southWest",
  "west",
  "northWest",
];

function fontFamily(style: Live2dSettings["bubbleFontStyle"]): string {
  switch (style) {
    case "rounded":
      return '"Microsoft YaHei UI", "Arial Rounded MT Bold", sans-serif';
    case "serif":
      return 'SimSun, "Songti SC", serif';
    case "monospace":
      return '"Cascadia Mono", Consolas, monospace';
    default:
      return '"Microsoft YaHei UI", system-ui, sans-serif';
  }
}

function rgba(hex: string, opacity: number): string {
  const value = Number.parseInt(hex.slice(1), 16);
  const red = (value >> 16) & 255;
  const green = (value >> 8) & 255;
  const blue = value & 255;
  return `rgba(${red}, ${green}, ${blue}, ${opacity})`;
}

export function Live2dBubbleSurface({
  surface,
}: Readonly<{ surface: BubbleSurface }>) {
  const cursor = useRef(emptyLive2dControlCursor);
  const resizeGesture = useRef<ResizeGesture | null>(null);
  const [settings, setSettings] = useState(defaultLive2dSettings);
  const settingsRef = useRef(settings);
  settingsRef.current = settings;
  const [reply, setReply] = useState("");
  const [status, setStatus] = useState<{
    phase: Live2dActivityPhase;
    text: string;
  } | null>(null);
  const [editing, setEditing] = useState(false);
  const [contextMenu, setContextMenu] = useState<{
    x: number;
    y: number;
  } | null>(null);
  const [surfaceError, setSurfaceError] = useState<string | null>(null);
  const [replyExpiry] = useState(() =>
    createLive2dReplyExpiryController(
      {
        now: () => performance.now(),
        schedule: (callback, delayMs) => window.setTimeout(callback, delayMs),
        cancel: (timerId) => clearTimeout(timerId),
      },
      () => {
        setReply("");
        void hideLive2dSurface().catch(() => {
          setSurfaceError("对话气泡暂时无法自动关闭");
        });
      },
    ),
  );

  useEffect(() => {
    document.documentElement.dataset.yichenSurface = "live2d-bubble";
    document.documentElement.dataset.live2dBubbleKind = surface;
    document.title =
      surface === "reply" ? "易辰 Live2D 对话气泡" : "易辰 Live2D 状态气泡";
    return () => {
      delete document.documentElement.dataset.yichenSurface;
      delete document.documentElement.dataset.live2dBubbleKind;
    };
  }, [surface]);

  useEffect(() => {
    let disposed = false;
    const unlisteners: Array<() => void> = [];
    const readyTimers: number[] = [];
    let readyConfirmed = false;
    const reportSurfaceFailure = (reason: unknown, code: string) => {
      void reportLive2dOverlayStatus({
        status: "failed",
        message:
          reason instanceof Error && reason.message !== ""
            ? `${code}: ${reason.message}`
            : code,
      }).catch(() => undefined);
      if (!disposed) {
        setSurfaceError(
          surface === "reply"
            ? "对话气泡连接失败，请重新开启 AI 形象"
            : "状态气泡连接失败，请重新开启 AI 形象",
        );
      }
    };
    const register = (promise: Promise<() => void>) =>
      promise.then((remove) => {
        if (disposed) remove();
        else unlisteners.push(remove);
      });
    void Promise.all([
      register(listenLive2dSettings(setSettings)),
      register(
        listenLive2dBubblesEditing((active) => {
          if (active) replyExpiry.pause();
          else replyExpiry.resume();
          setEditing(active);
          setContextMenu(null);
        }),
      ),
      register(
        listenLive2dControl((message) => {
          const accepted = acceptLive2dControlMessage(cursor.current, message);
          cursor.current = accepted.cursor;
          const control = accepted.control;
          if (control === null) return;
          if (surface === "reply" && control.kind === "reply") {
            setReply(control.text);
            replyExpiry.show(settingsRef.current.bubbleDurationMs);
          }
          if (surface === "status" && control.kind === "status") {
            setStatus(
              control.phase === null || control.text === null
                ? null
                : { phase: control.phase, text: control.text },
            );
          }
        }),
      ),
    ])
      .then(() => {
        if (disposed) return;
        const announceReady = (reportFailure = false) => {
          if (disposed) return;
          void announceLive2dReady()
            .then(() => {
              readyConfirmed = true;
            })
            .catch((reason: unknown) => {
              if (reportFailure && !readyConfirmed) {
                reportSurfaceFailure(
                  reason,
                  "live2d.bubble_ready_delivery_failed",
                );
              }
            });
        };
        announceReady();
        readyTimers.push(window.setTimeout(announceReady, 250));
        readyTimers.push(window.setTimeout(() => announceReady(true), 1_000));
      })
      .catch((reason: unknown) =>
        reportSurfaceFailure(reason, "live2d.bubble_listener_failed"),
      );
    return () => {
      disposed = true;
      for (const remove of unlisteners) remove();
      for (const readyTimer of readyTimers) clearTimeout(readyTimer);
      replyExpiry.clear();
    };
  }, [replyExpiry, surface]);

  useEffect(() => {
    if (contextMenu === null) return;
    const close = () => setContextMenu(null);
    window.addEventListener("blur", close);
    return () => window.removeEventListener("blur", close);
  }, [contextMenu]);

  const style = {
    "--live2d-bubble-font-size": `${settings.bubbleFontSize}px`,
    "--live2d-bubble-font-family": fontFamily(settings.bubbleFontStyle),
    "--live2d-bubble-background": rgba(
      settings.bubbleBackgroundColor,
      settings.bubbleOpacity,
    ),
    "--live2d-bubble-border": settings.bubbleBorderColor,
  } as CSSProperties;

  function beginMove(event: ReactPointerEvent<HTMLElement>) {
    if (!editing || event.button !== 0) return;
    event.preventDefault();
    const sessionOwner = settings.runtimeSessionOwner;
    if (sessionOwner === null || settings.runtimeGeneration <= 0) return;
    void startLive2dWindowDrag({
      sessionOwner,
      generation: settings.runtimeGeneration,
    }).catch((reason: unknown) => {
      console.error("[YICHEN-LIVE2D-BUBBLE-DRAG-FAILED]", reason);
    });
  }

  async function beginResize(
    event: ReactPointerEvent<HTMLButtonElement>,
    edge: ResizeEdge,
  ) {
    if (event.button !== 0) return;
    event.preventDefault();
    event.stopPropagation();
    const target = event.currentTarget;
    const pointerId = event.pointerId;
    const screenX = event.screenX;
    const screenY = event.screenY;
    target.setPointerCapture(pointerId);
    const geometry = await captureLive2dSurfaceGeometry();
    if (!target.hasPointerCapture(pointerId)) return;
    resizeGesture.current = {
      pointerId,
      edge,
      screenX,
      screenY,
      pixelRatio: window.devicePixelRatio || 1,
      geometry,
    };
  }

  function continueResize(event: ReactPointerEvent<HTMLButtonElement>) {
    const gesture = resizeGesture.current;
    if (gesture === null || gesture.pointerId !== event.pointerId) return;
    event.preventDefault();
    const geometry = resizeLive2dBubbleGeometry(
      gesture.geometry,
      gesture.edge,
      (event.screenX - gesture.screenX) * gesture.pixelRatio,
      (event.screenY - gesture.screenY) * gesture.pixelRatio,
    );
    void setLive2dSurfaceGeometry(geometry);
  }

  function finishResize(event: ReactPointerEvent<HTMLButtonElement>) {
    if (resizeGesture.current?.pointerId !== event.pointerId) return;
    resizeGesture.current = null;
    if (event.currentTarget.hasPointerCapture(event.pointerId)) {
      event.currentTarget.releasePointerCapture(event.pointerId);
    }
  }

  function openMenu(event: ReactMouseEvent<HTMLElement>) {
    event.preventDefault();
    const estimatedHeight = surface === "status" ? 44 : 128;
    setContextMenu({
      x: Math.max(6, Math.min(event.clientX, window.innerWidth - 170)),
      y: Math.max(
        0,
        Math.min(event.clientY, window.innerHeight - estimatedHeight),
      ),
    });
  }

  async function confirmGeometry() {
    try {
      const layout = await captureLive2dBubbleLayout();
      await reportLive2dBubbleLayoutDraft(layout);
      await setLive2dBubblesEditing(false);
      replyExpiry.resume();
      setEditing(false);
    } catch {
      setSurfaceError("气泡布局暂时无法保存");
    }
  }

  const visibleText =
    surfaceError ??
    (surface === "reply" ? reply : (status?.text ?? "正在处理"));

  return (
    <main
      className={`live2d-bubble-window live2d-bubble-window--${surface}`}
      style={style}
      onContextMenu={openMenu}
    >
      <section
        className={`live2d-detached-bubble${editing ? " is-editing" : ""}`}
        data-phase={surfaceError === null ? status?.phase : "failed"}
        onPointerDown={beginMove}
      >
        {surface === "status" && !editing ? (
          <span className="live2d-detached-bubble__spinner" />
        ) : null}
        <span>{editing ? "拖动气泡调整位置" : visibleText}</span>
      </section>
      {editing ? (
        <>
          {surface === "reply" ? (
            <button
              type="button"
              className="live2d-bubble-confirm"
              onClick={() => void confirmGeometry()}
              {...effectAttributes("press_feedback")}
            >
              <Check size={15} /> 保存气泡布局
            </button>
          ) : null}
          {surface === "reply"
            ? resizeEdges.map((edge) => (
                <button
                  type="button"
                  key={edge}
                  aria-label={`调整气泡 ${edge}`}
                  className={`live2d-bubble-resize live2d-bubble-resize--${edge}`}
                  onPointerDown={(event) => void beginResize(event, edge)}
                  onPointerMove={continueResize}
                  onPointerUp={finishResize}
                  onPointerCancel={finishResize}
                />
              ))
            : null}
        </>
      ) : null}
      {contextMenu === null ? null : (
        <div
          className="live2d-context-menu live2d-bubble-context-menu"
          role="menu"
          style={{ left: contextMenu.x, top: contextMenu.y }}
          onContextMenu={(event) => event.preventDefault()}
        >
          {surface === "reply" ? (
            <button
              type="button"
              role="menuitem"
              onClick={() => {
                setContextMenu(null);
                void hideLive2dSurface();
              }}
              {...effectAttributes("press_feedback")}
            >
              <X size={15} /> 关闭气泡
            </button>
          ) : null}
          <button
            type="button"
            role="menuitem"
            onClick={() => {
              setContextMenu(null);
              void setLive2dBubblesEditing(true);
            }}
            {...effectAttributes("press_feedback")}
          >
            <Move size={15} /> 调节气泡
          </button>
        </div>
      )}
    </main>
  );
}
