import {
  type AiFloatingState,
  hasAiAttachmentCapacity,
} from "./ai-floating-state.js";

type AttachmentAvailabilityState = Pick<
  AiFloatingState,
  "activeRequestId" | "pendingAttachments" | "stagingAttachments"
>;

export function canAcceptAiAttachmentBatch(
  state: AttachmentAvailabilityState,
  incomingCount: number,
): boolean {
  return canAcceptAiAttachmentCount(
    state.activeRequestId,
    state.stagingAttachments,
    state.pendingAttachments.length,
    incomingCount,
  );
}

export function canAcceptAiAttachmentCount(
  _activeRequestId: string | null,
  stagingAttachments: boolean,
  pendingCount: number,
  incomingCount: number,
): boolean {
  return (
    !stagingAttachments && hasAiAttachmentCapacity(pendingCount, incomingCount)
  );
}

export type RectBounds = Readonly<{
  left: number;
  right: number;
  top: number;
  bottom: number;
}>;

export function pointInsideBounds(
  bounds: RectBounds,
  x: number,
  y: number,
): boolean {
  return (
    Number.isFinite(x) &&
    Number.isFinite(y) &&
    x >= bounds.left &&
    x <= bounds.right &&
    y >= bounds.top &&
    y <= bounds.bottom
  );
}

export type MenuKeyboardAction =
  | Readonly<{ type: "close" }>
  | Readonly<{ type: "focus"; index: number }>
  | null;

export function menuKeyboardAction(
  key: string,
  currentIndex: number,
  itemCount: number,
): MenuKeyboardAction {
  if (key === "Escape") return { type: "close" };
  if (itemCount <= 0) return null;
  switch (key) {
    case "ArrowDown":
      return {
        type: "focus",
        index: currentIndex < 0 ? 0 : (currentIndex + 1) % itemCount,
      };
    case "ArrowUp":
      return {
        type: "focus",
        index:
          currentIndex < 0
            ? itemCount - 1
            : (currentIndex - 1 + itemCount) % itemCount,
      };
    case "Home":
      return { type: "focus", index: 0 };
    case "End":
      return { type: "focus", index: itemCount - 1 };
    default:
      return null;
  }
}

export function opensMenuFromTrigger(key: string): boolean {
  return key === "ArrowDown" || key === "ArrowUp";
}
