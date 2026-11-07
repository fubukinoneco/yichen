export const UNKNOWN_ERROR_MESSAGE_KEY = "error.system.unknown";
export const DEFAULT_UNKNOWN_ERROR_MESSAGE = "当前操作未完成，请稍后重试。";

export function resolveSafeMessage(
  messageKey: string,
  resolveMessage: (messageKey: string) => string,
): string {
  const resolved = resolvedMessage(messageKey, resolveMessage);
  if (resolved !== null) return resolved;
  return (
    resolvedMessage(UNKNOWN_ERROR_MESSAGE_KEY, resolveMessage) ??
    DEFAULT_UNKNOWN_ERROR_MESSAGE
  );
}

function resolvedMessage(
  messageKey: string,
  resolveMessage: (messageKey: string) => string,
): string | null {
  if (!/^[a-z0-9_]+(?:\.[a-z0-9_]+)+$/.test(messageKey)) {
    return null;
  }
  try {
    const value = resolveMessage(messageKey).trim();
    if (
      !value ||
      value === messageKey ||
      /^[a-z0-9_]+(?:\.[a-z0-9_]+)+$/.test(value) ||
      value.length > 512
    ) {
      return null;
    }
    return value;
  } catch {
    return null;
  }
}
