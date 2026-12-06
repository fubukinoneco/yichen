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
