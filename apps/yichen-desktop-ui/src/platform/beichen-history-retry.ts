export type BeichenHistoryRetryPort = Readonly<{
  isCurrent: () => boolean;
  load: () => Promise<void>;
  errorCode: (error: unknown) => string;
  reportRetry: (code: string) => void;
  pause: (delayMs: number) => Promise<void>;
}>;

export async function retryBeichenHistoryLoad(
  port: BeichenHistoryRetryPort,
): Promise<void> {
  const maxDelayMs = 5_000;
  let retryDelayMs = 500;
  let lastReportedCode: string | null = null;
  while (port.isCurrent()) {
    try {
      await port.load();
      return;
    } catch (error: unknown) {
      if (!port.isCurrent()) return;
      const code = port.errorCode(error);
      if (
        (code !== "beichen.conversation_history_busy" || retryDelayMs === maxDelayMs) &&
        code !== lastReportedCode
      ) {
        lastReportedCode = code;
        port.reportRetry(code);
      }
      await port.pause(retryDelayMs);
      retryDelayMs = Math.min(retryDelayMs * 2, maxDelayMs);
    }
  }
}
