export type BeichenHistoryRetryPort = Readonly<{
  isCurrent: () => boolean;
  load: () => Promise<void>;
  errorCode: (error: unknown) => string;
  reportFailure: (code: string) => void;
  pause: (delayMs: number) => Promise<void>;
}>;

export async function retryBeichenHistoryLoad(
  port: BeichenHistoryRetryPort,
): Promise<void> {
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
        code !== "beichen.conversation_history_busy" &&
        code !== lastReportedCode
      ) {
        lastReportedCode = code;
        port.reportFailure(code);
      }
      await port.pause(retryDelayMs);
      retryDelayMs = Math.min(retryDelayMs * 2, 5_000);
    }
  }
}
