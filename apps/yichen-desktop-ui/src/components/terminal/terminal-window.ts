import {
  type PointerEvent,
  useCallback,
  useEffect,
  useRef,
  useState,
} from "react";
import {
  type ResizeDirection,
  resizeRect,
} from "../../windows/window-interaction.js";
import type { WindowRect } from "../../windows/window-state.js";

type Bounds = Readonly<{ width: number; height: number }>;
const margin = 8;

function viewport(): Bounds {
  return typeof window === "undefined"
    ? { width: 1024, height: 768 }
    : { width: window.innerWidth, height: window.innerHeight };
}

export function constrainTerminalRect(
  rect: WindowRect,
  bounds: Bounds,
): WindowRect {
  const width = Math.min(
    Math.max(320, rect.width),
    Math.max(1, bounds.width - margin * 2),
  );
  const height = Math.min(
    Math.max(240, rect.height),
    Math.max(1, bounds.height - margin * 2),
  );
  return {
    width,
    height,
    x: Math.max(margin, Math.min(rect.x, bounds.width - margin - width)),
    y: Math.max(margin, Math.min(rect.y, bounds.height - margin - height)),
  };
}

export function resizeTerminalRect(
  rect: WindowRect,
  direction: ResizeDirection,
  dx: number,
  dy: number,
  bounds: Bounds,
): WindowRect {
  const current = constrainTerminalRect(rect, bounds);
  return constrainTerminalRect(
    resizeRect(
      current,
      direction,
      dx,
      dy,
      Math.min(440, bounds.width - margin * 2),
      Math.min(280, bounds.height - margin * 2),
      bounds.width - margin,
      bounds.height - margin,
    ),
    bounds,
  );
}

export function useTerminalWindow(enabled: boolean) {
  const [rect, setRect] = useState(() =>
    constrainTerminalRect(
      { x: 32, y: 64, width: 960, height: 620 },
      viewport(),
    ),
  );
  const [maximized, setMaximized] = useState(false);
  const [bounds, setBounds] = useState(viewport);
  const interaction = useRef<{
    id: number;
    target: HTMLElement;
    x: number;
    y: number;
    rect: WindowRect;
    direction: ResizeDirection | null;
  } | null>(null);

  const finish = useCallback(() => {
    const current = interaction.current;
    interaction.current = null;
    if (current?.target.hasPointerCapture(current.id))
      current.target.releasePointerCapture(current.id);
  }, []);

  useEffect(() => {
    if (!enabled) return;
    const resized = () => {
      finish();
      const next = viewport();
      setBounds(next);
      setRect((current) => constrainTerminalRect(current, next));
    };
    window.addEventListener("resize", resized);
    window.addEventListener("blur", finish);
    return () => {
      finish();
      window.removeEventListener("resize", resized);
      window.removeEventListener("blur", finish);
    };
  }, [enabled, finish]);

  const start = (
    event: PointerEvent<HTMLElement>,
    direction: ResizeDirection | null,
  ) => {
    if (!enabled || maximized || event.button !== 0) return;
    if (
      direction === null &&
      (event.target as HTMLElement).closest("button,input,select,a")
    )
      return;
    event.preventDefault();
    event.currentTarget.setPointerCapture(event.pointerId);
    interaction.current = {
      id: event.pointerId,
      target: event.currentTarget,
      x: event.clientX,
      y: event.clientY,
      rect,
      direction,
    };
  };
  const move = (event: PointerEvent<HTMLElement>) => {
    const current = interaction.current;
    if (!current || current.id !== event.pointerId) return;
    const dx = event.clientX - current.x;
    const dy = event.clientY - current.y;
    setRect(
      current.direction
        ? resizeTerminalRect(current.rect, current.direction, dx, dy, bounds)
        : constrainTerminalRect(
            { ...current.rect, x: current.rect.x + dx, y: current.rect.y + dy },
            bounds,
          ),
    );
  };
  const displayed = maximized
    ? {
        x: margin,
        y: margin,
        width: bounds.width - margin * 2,
        height: bounds.height - margin * 2,
      }
    : rect;
  return {
    style: enabled
      ? {
          left: displayed.x,
          top: displayed.y,
          width: displayed.width,
          height: displayed.height,
        }
      : undefined,
    maximized,
    toggleMaximized: () => {
      finish();
      setMaximized((value) => !value);
    },
    start,
    pointerEvents: {
      onPointerMove: move,
      onPointerUp: finish,
      onPointerCancel: finish,
      onLostPointerCapture: finish,
    },
    resizeBy: (direction: ResizeDirection, dx: number, dy: number) =>
      setRect((current) =>
        resizeTerminalRect(current, direction, dx, dy, bounds),
      ),
  };
}
