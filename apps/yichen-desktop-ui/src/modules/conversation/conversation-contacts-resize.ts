import { type CSSProperties, type KeyboardEvent, type PointerEvent, useId, useLayoutEffect, useRef, useState } from "react";

const DEFAULT_WIDTH = 224;
const MIN_WIDTH = 76;
const MAX_WIDTH = 420;
const COMPACT_WIDTH = 132;
const KEYBOARD_STEP = 16;
const CHAT_MIN_WIDTH = 360;
const SPLITTER_WIDTH = 6;
export const CONVERSATION_MOBILE_MAX_WIDTH = 620;

export function conversationContactsWidthBounds(containerWidth: number) {
  const safeWidth = Number.isFinite(containerWidth) ? Math.max(0, containerWidth) : 0;
  return { min: MIN_WIDTH, max: Math.max(MIN_WIDTH, Math.min(MAX_WIDTH, safeWidth - SPLITTER_WIDTH - CHAT_MIN_WIDTH)) };
}

export function clampConversationContactsWidth(width: number, containerWidth: number): number {
  const { min, max } = conversationContactsWidthBounds(containerWidth);
  return Math.round(Math.min(max, Math.max(min, Number.isFinite(width) ? width : DEFAULT_WIDTH)));
}

export function conversationContactsWidthForKey(width: number, key: string, containerWidth: number): number | null {
  switch (key) {
    case "ArrowLeft": return clampConversationContactsWidth(width - KEYBOARD_STEP, containerWidth);
    case "ArrowRight": return clampConversationContactsWidth(width + KEYBOARD_STEP, containerWidth);
    case "Home": return MIN_WIDTH;
    case "End": return conversationContactsWidthBounds(containerWidth).max;
    default: return null;
  }
}

export function useConversationContactsResize(enabled: boolean) {
  const surfaceRef = useRef<HTMLElement>(null);
  const contactsId = useId();
  const [width, setWidth] = useState(DEFAULT_WIDTH);
  const [max, setMax] = useState(MAX_WIDTH);
  const [resizing, setResizing] = useState(false);
  const drag = useRef<{ handle: HTMLHRElement; pointerId: number; x: number; width: number; scale: number } | null>(null);

  useLayoutEffect(() => {
    const surface = surfaceRef.current;
    setResizing(false);
    if (!enabled || surface === null) return;
    const measure = () => {
      const containerWidth = surface.clientWidth;
      if (containerWidth <= CONVERSATION_MOBILE_MAX_WIDTH) return;
      setMax(conversationContactsWidthBounds(containerWidth).max);
      setWidth((current) => clampConversationContactsWidth(current, containerWidth));
    };
    measure();
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(measure);
    observer?.observe(surface);
    return () => {
      observer?.disconnect();
      const pointer = drag.current;
      drag.current = null;
      if (pointer?.handle.hasPointerCapture(pointer.pointerId)) pointer.handle.releasePointerCapture(pointer.pointerId);
    };
  }, [enabled]);

  function onPointerDown(event: PointerEvent<HTMLHRElement>) {
    const surface = surfaceRef.current;
    if (!enabled || event.button !== 0 || !event.isPrimary || drag.current !== null ||
      surface === null || surface.clientWidth <= CONVERSATION_MOBILE_MAX_WIDTH) return;
    const handle = event.currentTarget;
    const scale = surface.getBoundingClientRect().width / surface.clientWidth;
    if (scale <= 0) return;
    try { handle.setPointerCapture(event.pointerId); } catch { return; }
    event.preventDefault();
    handle.focus({ preventScroll: true });
    drag.current = { handle, pointerId: event.pointerId, x: event.clientX, width, scale };
    setResizing(true);
  }

  function onPointerMove(event: PointerEvent<HTMLHRElement>) {
    const pointer = drag.current;
    const containerWidth = surfaceRef.current?.clientWidth ?? 0;
    if (pointer?.pointerId !== event.pointerId || containerWidth <= CONVERSATION_MOBILE_MAX_WIDTH) return;
    setWidth(clampConversationContactsWidth(pointer.width + (event.clientX - pointer.x) / pointer.scale, containerWidth));
  }

  function onLostPointerCapture(event: PointerEvent<HTMLHRElement>) {
    if (drag.current?.pointerId !== event.pointerId) return;
    drag.current = null;
    setResizing(false);
  }

  function finish(event: PointerEvent<HTMLHRElement>) {
    onLostPointerCapture(event);
    if (event.currentTarget.hasPointerCapture(event.pointerId)) event.currentTarget.releasePointerCapture(event.pointerId);
  }

  function onKeyDown(event: KeyboardEvent<HTMLHRElement>) {
    const containerWidth = surfaceRef.current?.clientWidth ?? 0;
    if (!enabled || containerWidth <= CONVERSATION_MOBILE_MAX_WIDTH) return;
    const next = conversationContactsWidthForKey(width, event.key, containerWidth);
    if (next === null) return;
    event.preventDefault();
    setWidth(next);
  }

  const compact = width <= COMPACT_WIDTH;
  return {
    surfaceRef,
    contactsId,
    compact,
    resizing: enabled && resizing,
    style: { "--conversation-contacts-width": `${width}px` } as CSSProperties,
    separator: {
      tabIndex: 0, "aria-label": "调整联系人列表宽度", "aria-controls": contactsId, "aria-orientation": "vertical" as const,
      "aria-valuemin": MIN_WIDTH, "aria-valuemax": max, "aria-valuenow": width,
      "aria-valuetext": compact ? "仅显示头像" : `${width} 像素`,
      title: "拖动以调整联系人列表宽度",
      onPointerDown, onPointerMove, onPointerUp: finish, onPointerCancel: finish, onLostPointerCapture, onKeyDown,
    },
  };
}
