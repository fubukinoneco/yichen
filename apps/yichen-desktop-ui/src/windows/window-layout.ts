import type {
  DesktopWindowRecord,
  WindowRect,
  WindowViewport,
} from "./window-state.js";

export const WINDOW_MAGNET_GAP = 6;
export const WINDOW_MAGNET_THRESHOLD = 18;
export const WINDOW_MAGNET_RELEASE_MS = 1_000;

export type WindowMagnetGuide = Readonly<{
  id: string;
  orientation: "horizontal" | "vertical";
  x: number;
  y: number;
  width: number;
  height: number;
}>;

export function windowRectsOverlap(
  left: WindowRect,
  right: WindowRect,
): boolean {
  return (
    left.x < right.x + right.width &&
    left.x + left.width > right.x &&
    left.y < right.y + right.height &&
    left.y + left.height > right.y
  );
}

export function windowOverlapsAny(
  rect: WindowRect,
  windowId: string,
  windows: ReadonlyArray<DesktopWindowRecord>,
): boolean {
  return windows.some(
    (window) => window.id !== windowId && windowRectsOverlap(rect, window.rect),
  );
}

export function overlappingWindowPairs(
  windows: ReadonlyArray<DesktopWindowRecord>,
): ReadonlyArray<readonly [string, string]> {
  const pairs: Array<readonly [string, string]> = [];
  for (let left = 0; left < windows.length; left += 1) {
    for (let right = left + 1; right < windows.length; right += 1) {
      const first = windows[left];
      const second = windows[right];
      if (first && second && windowRectsOverlap(first.rect, second.rect)) {
        pairs.push([first.id, second.id]);
      }
    }
  }
  return pairs;
}

export function snapWindowRect(
  rect: WindowRect,
  windowId: string,
  windows: ReadonlyArray<DesktopWindowRecord>,
  viewport: WindowViewport,
): WindowRect {
  const others = windows.filter((window) => window.id !== windowId);
  const xCandidates = [0, viewport.width - rect.width];
  const yCandidates = [0, viewport.height - rect.height];
  for (const other of others) {
    if (
      rangesOverlap(
        rect.y,
        rect.y + rect.height,
        other.rect.y,
        other.rect.y + other.rect.height,
      )
    ) {
      xCandidates.push(
        other.rect.x + other.rect.width + WINDOW_MAGNET_GAP,
        other.rect.x - rect.width - WINDOW_MAGNET_GAP,
      );
    }
    if (
      rangesOverlap(
        rect.x,
        rect.x + rect.width,
        other.rect.x,
        other.rect.x + other.rect.width,
      )
    ) {
      yCandidates.push(
        other.rect.y + other.rect.height + WINDOW_MAGNET_GAP,
        other.rect.y - rect.height - WINDOW_MAGNET_GAP,
      );
    }
  }
  return {
    ...rect,
    x: nearestWithin(rect.x, xCandidates, WINDOW_MAGNET_THRESHOLD),
    y: nearestWithin(rect.y, yCandidates, WINDOW_MAGNET_THRESHOLD),
  };
}

export function snapResizedWindowRect(
  rect: WindowRect,
  windowId: string,
  direction: string,
  windows: ReadonlyArray<DesktopWindowRecord>,
): WindowRect {
  let left = rect.x;
  let right = rect.x + rect.width;
  let top = rect.y;
  let bottom = rect.y + rect.height;
  const horizontalTargets: number[] = [];
  const verticalTargets: number[] = [];
  for (const other of windows) {
    if (other.id === windowId) continue;
    if (
      rangesOverlap(top, bottom, other.rect.y, other.rect.y + other.rect.height)
    ) {
      horizontalTargets.push(
        other.rect.x - WINDOW_MAGNET_GAP,
        other.rect.x + other.rect.width + WINDOW_MAGNET_GAP,
      );
    }
    if (
      rangesOverlap(left, right, other.rect.x, other.rect.x + other.rect.width)
    ) {
      verticalTargets.push(
        other.rect.y - WINDOW_MAGNET_GAP,
        other.rect.y + other.rect.height + WINDOW_MAGNET_GAP,
      );
    }
  }
  if (direction.includes("e")) {
    right = nearestWithin(right, horizontalTargets, WINDOW_MAGNET_THRESHOLD);
  }
  if (direction.includes("w")) {
    left = nearestWithin(left, horizontalTargets, WINDOW_MAGNET_THRESHOLD);
  }
  if (direction.includes("s")) {
    bottom = nearestWithin(bottom, verticalTargets, WINDOW_MAGNET_THRESHOLD);
  }
  if (direction.includes("n")) {
    top = nearestWithin(top, verticalTargets, WINDOW_MAGNET_THRESHOLD);
  }
  return {
    x: left,
    y: top,
    width: right - left,
    height: bottom - top,
  };
}

export function magnetGuides(
  windows: ReadonlyArray<DesktopWindowRecord>,
): ReadonlyArray<WindowMagnetGuide> {
  const guides: WindowMagnetGuide[] = [];
  for (let left = 0; left < windows.length; left += 1) {
    for (let right = left + 1; right < windows.length; right += 1) {
      const first = windows[left];
      const second = windows[right];
      if (!first || !second) continue;
      const verticalStart = Math.max(first.rect.y, second.rect.y);
      const verticalEnd = Math.min(
        first.rect.y + first.rect.height,
        second.rect.y + second.rect.height,
      );
      if (verticalEnd > verticalStart) {
        const firstGap = second.rect.x - (first.rect.x + first.rect.width);
        const secondGap = first.rect.x - (second.rect.x + second.rect.width);
        if (firstGap === WINDOW_MAGNET_GAP || secondGap === WINDOW_MAGNET_GAP) {
          const x =
            firstGap === WINDOW_MAGNET_GAP
              ? first.rect.x + first.rect.width
              : second.rect.x + second.rect.width;
          guides.push({
            id: `v:${first.id}:${second.id}`,
            orientation: "vertical",
            x,
            y: verticalStart,
            width: WINDOW_MAGNET_GAP,
            height: verticalEnd - verticalStart,
          });
        }
      }
      const horizontalStart = Math.max(first.rect.x, second.rect.x);
      const horizontalEnd = Math.min(
        first.rect.x + first.rect.width,
        second.rect.x + second.rect.width,
      );
      if (horizontalEnd > horizontalStart) {
        const firstGap = second.rect.y - (first.rect.y + first.rect.height);
        const secondGap = first.rect.y - (second.rect.y + second.rect.height);
        if (firstGap === WINDOW_MAGNET_GAP || secondGap === WINDOW_MAGNET_GAP) {
          const y =
            firstGap === WINDOW_MAGNET_GAP
              ? first.rect.y + first.rect.height
              : second.rect.y + second.rect.height;
          guides.push({
            id: `h:${first.id}:${second.id}`,
            orientation: "horizontal",
            x: horizontalStart,
            y,
            width: horizontalEnd - horizontalStart,
            height: WINDOW_MAGNET_GAP,
          });
        }
      }
    }
  }
  return guides;
}

function nearestWithin(
  value: number,
  candidates: ReadonlyArray<number>,
  threshold: number,
): number {
  let nearest = value;
  let distance = threshold + 1;
  for (const candidate of candidates) {
    const nextDistance = Math.abs(candidate - value);
    if (nextDistance <= threshold && nextDistance < distance) {
      nearest = candidate;
      distance = nextDistance;
    }
  }
  return nearest;
}

function rangesOverlap(
  firstStart: number,
  firstEnd: number,
  secondStart: number,
  secondEnd: number,
): boolean {
  return firstStart < secondEnd && firstEnd > secondStart;
}
