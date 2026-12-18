import { type CSSProperties, type KeyboardEvent, type PointerEvent, createContext, useCallback, useContext, useId, useLayoutEffect, useRef, useState } from "react";

const DEFAULT_WIDTH = 224;
const MIN_WIDTH = 76;
const MAX_WIDTH = 420;
const COMPACT_WIDTH = 132;
const KEYBOARD_STEP = 16;
const CHAT_MIN_WIDTH = 360;
const SPLITTER_WIDTH = 6;
export const CONVERSATION_MOBILE_MAX_WIDTH = 620;
const SPLIT_WIDTH = CONVERSATION_MOBILE_MAX_WIDTH + 1;
export const ConversationPageContext = createContext(false);

export function conversationContactsWidthBounds(containerWidth: number, chatWidth = CHAT_MIN_WIDTH) {
  const safeWidth = Number.isFinite(containerWidth) ? Math.max(0, containerWidth) : 0;
  return { min: MIN_WIDTH, max: Math.max(MIN_WIDTH, Math.min(MAX_WIDTH, safeWidth - SPLITTER_WIDTH - chatWidth)) };
}

export function clampConversationContactsWidth(width: number, containerWidth: number, chatWidth = CHAT_MIN_WIDTH): number {
  const { min, max } = conversationContactsWidthBounds(containerWidth, chatWidth);
  return Math.round(Math.min(max, Math.max(min, Number.isFinite(width) ? width : DEFAULT_WIDTH)));
}

export function conversationContactsWidthForKey(width: number, key: string, containerWidth: number, chatWidth = CHAT_MIN_WIDTH): number | null {
  switch (key) {
    case "ArrowLeft": return clampConversationContactsWidth(width - KEYBOARD_STEP, containerWidth, chatWidth);
    case "ArrowRight": return clampConversationContactsWidth(width + KEYBOARD_STEP, containerWidth, chatWidth);
    case "Home": return MIN_WIDTH;
    case "End": return conversationContactsWidthBounds(containerWidth, chatWidth).max;
    default: return null;
  }
}

type ConversationPane = "contacts" | "chat";

export function useConversationContactsResize(enabled: boolean, presentation: "split" | "contacts") {
  const surfaceRef = useRef<HTMLElement>(null);
  const backRef = useRef<HTMLButtonElement>(null);
  const contactsId = useId();
  const fullPage = useContext(ConversationPageContext);
  const [wantedWidth, setWantedWidth] = useState<number | null>(null);
  const [measured, setMeasured] = useState<Readonly<{ width: number; height: number }> | null>(null);
  const [mobilePane, setMobilePane] = useState<ConversationPane>("contacts");
  const [resizing, setResizing] = useState(false);
  const focusPane = useRef<ConversationPane | null>(null);
  const drag = useRef<{ handle: HTMLHRElement; pointerId: number; x: number; width: number; scale: number } | null>(null);
  const singlePane = presentation === "contacts" || (measured !== null && measured.width < SPLIT_WIDTH);
  const containerWidth = measured?.width ?? CHAT_MIN_WIDTH + SPLITTER_WIDTH + MAX_WIDTH;
  const defaultWidth = fullPage ? Math.min(320, Math.max(DEFAULT_WIDTH, containerWidth * 0.22)) : DEFAULT_WIDTH;
  const width = clampConversationContactsWidth(wantedWidth ?? defaultWidth, containerWidth);
  const { max } = conversationContactsWidthBounds(containerWidth);

  function releaseDrag() {
    const pointer = drag.current;
    drag.current = null;
    if (pointer?.handle.hasPointerCapture(pointer.pointerId)) pointer.handle.releasePointerCapture(pointer.pointerId);
  }

  useLayoutEffect(() => {
    const surface = surfaceRef.current;
    setResizing(false);
    if (!enabled || surface === null) return;
    const measure = () => {
      const { clientWidth: width, clientHeight: height } = surface;
      if (width <= 0) return;
      setMeasured((current) => current?.width === width && current.height === height ? current : { width, height });
    };
    measure();
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(measure);
    observer?.observe(surface);
    return () => {
      observer?.disconnect();
      releaseDrag();
    };
  }, [enabled]);

  useLayoutEffect(() => {
    if (!singlePane) return;
    releaseDrag();
    setResizing(false);
  }, [singlePane]);

  const showPane = useCallback((next: ConversationPane) => {
    if (surfaceRef.current?.contains(document.activeElement)) focusPane.current = next;
    setMobilePane(next);
  }, []);

  useLayoutEffect(() => {
    const next = focusPane.current;
    focusPane.current = null;
    if (!singlePane || next !== mobilePane) return;
    const list = document.getElementById(contactsId);
    const target = next === "chat" ? backRef.current : list?.querySelector<HTMLElement>('button[aria-current="page"]') ??
      list?.querySelector<HTMLElement>('.conversation-sidebar__back, .conversation-module__settings-trigger, input[type="search"]');
    target?.focus({ preventScroll: true });
  });

  function onPointerDown(event: PointerEvent<HTMLHRElement>) {
    const surface = surfaceRef.current;
    if (!enabled || event.button !== 0 || !event.isPrimary || drag.current !== null ||
      singlePane || surface === null || surface.clientWidth < SPLIT_WIDTH) return;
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
    if (pointer?.pointerId !== event.pointerId || singlePane || containerWidth < SPLIT_WIDTH) return;
    setWantedWidth(clampConversationContactsWidth(pointer.width + (event.clientX - pointer.x) / pointer.scale, containerWidth));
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
    if (!enabled || singlePane || containerWidth < SPLIT_WIDTH) return;
    const next = conversationContactsWidthForKey(width, event.key, containerWidth);
    if (next === null) return;
    event.preventDefault();
    setWantedWidth(next);
  }

  const compact = !singlePane && width <= COMPACT_WIDTH;
  return {
    surfaceRef,
    backRef,
    contactsId,
    compact,
    singlePane,
    mobilePane,
    showPane,
    resizing: enabled && resizing,
    style: {
      "--conversation-contacts-width": `${width}px`,
      "--conversation-contact-actions-max-height": measured ? `${Math.max(32, measured.height - 102)}px` : undefined,
    } as CSSProperties,
    separator: {
      tabIndex: 0, "aria-label": "调整联系人列表宽度", "aria-controls": contactsId, "aria-orientation": "vertical" as const,
      "aria-valuemin": MIN_WIDTH, "aria-valuemax": max, "aria-valuenow": width,
      "aria-valuetext": compact ? "仅显示头像" : `${width} 像素`,
      title: "拖动以调整联系人列表宽度",
      onPointerDown, onPointerMove, onPointerUp: finish, onPointerCancel: finish, onLostPointerCapture, onKeyDown,
    },
  };
}
