export const COMPONENT_AUTHOR_TIMEOUT_MAX_MS = 60_000;

export type ComponentAuthorTimeoutHandle = ReturnType<
  typeof globalThis.setTimeout
>;

export function scheduleComponentTimeout(
  handler: () => void,
  delayMs: number,
): ComponentAuthorTimeoutHandle {
  if (
    !Number.isSafeInteger(delayMs) ||
    delayMs < 0 ||
    delayMs > COMPONENT_AUTHOR_TIMEOUT_MAX_MS
  ) {
    throw new Error("component.author_timeout_invalid");
  }
  return globalThis.setTimeout(handler, delayMs);
}

export function cancelComponentTimeout(
  handle: ComponentAuthorTimeoutHandle,
): void {
  globalThis.clearTimeout(handle);
}

export function createComponentRequestId(): string {
  return globalThis.crypto.randomUUID();
}
