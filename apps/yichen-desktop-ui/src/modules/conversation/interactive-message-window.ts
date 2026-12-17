export const interactiveMessageWindowSize = 80;

// A numeric end pins an already-read page; null follows the newest records.
export function interactiveMessageWindow(length: number, end: number | null) {
  const stop = end === null ? length : Math.max(0, Math.min(length, end));
  return { start: Math.max(0, stop - interactiveMessageWindowSize), end: stop };
}

export function interactiveRecordWindow(length: number, index: number): number | null {
  const end = index + 1 + Math.floor(interactiveMessageWindowSize / 2);
  return end >= length ? null : Math.min(length, Math.max(interactiveMessageWindowSize, end));
}

const anchorSelector = "[data-interactive-record], [data-interactive-anchor]";
const roundDisclosure = "details.interactive-activity-group--round";
export type InteractiveReadingAnchor = Readonly<{ key: string; top: number; summary?: true }>;

export function interactiveReadingAnchor(surface: HTMLDivElement): InteractiveReadingAnchor | null {
  const viewport = surface.getBoundingClientRect();
  for (const row of surface.querySelectorAll<HTMLElement>(anchorSelector)) {
    const summary = row.dataset.interactiveAnchor;
    if (summary === undefined && row.closest(roundDisclosure)?.hasAttribute("open") === false) continue;
    const rect = row.getBoundingClientRect();
    const key = summary ?? row.dataset.interactiveRecord;
    if (key !== undefined && rect.bottom > viewport.top && rect.top < viewport.bottom && rect.height > 0) {
      return { key, top: rect.top - viewport.top, ...(summary === undefined ? {} : { summary: true }) };
    }
  }
  return null;
}

export function restoreInteractiveReadingAnchor(surface: HTMLDivElement, anchor: InteractiveReadingAnchor) {
  const rows = Array.from(surface.querySelectorAll<HTMLElement>(anchorSelector));
  const row = rows.find((item) => item.dataset.interactiveRecord === anchor.key);
  const disclosure = row?.closest<HTMLDetailsElement>(roundDisclosure);
  const summary = rows.find((item) => item.dataset.interactiveAnchor === anchor.key) ?? disclosure?.querySelector("summary");
  // A turn can finish while reading its process. Restore to the disclosure without expanding it implicitly.
  const target = anchor.summary || disclosure?.open === false ? summary ?? row : row ?? summary;
  if (target == null) return false;
  surface.scrollTop += target.getBoundingClientRect().top - surface.getBoundingClientRect().top - anchor.top;
  return true;
}

export function interactiveWheelStaysInChild(surface: HTMLDivElement, path: readonly EventTarget[]): boolean {
  const view = surface.ownerDocument.defaultView;
  if (view === null) return false;
  for (const item of path) {
    if (item === surface) break;
    if (!(item instanceof view.HTMLElement) || item.scrollHeight - item.clientHeight <= 1) continue;
    const { overflowY, overscrollBehaviorY } = view.getComputedStyle(item);
    if (/^(auto|scroll|overlay)$/u.test(overflowY) && (item.scrollHeight - item.scrollTop - item.clientHeight > 1 ||
      overscrollBehaviorY === "contain" || overscrollBehaviorY === "none")) return true;
  }
  return false;
}
