import type {
  BeichenConversationHistoryMessage,
  BeichenConversationHistoryMessagesResult,
} from "../../../../.tmp/yichen-contracts/index.js";

export type BeichenHistorySyncPort = Readonly<{
  isCurrent: () => boolean;
  load: () => Promise<void>;
  schedule: (callback: () => void, delayMs: number) => () => void;
}>;

/** One completion-driven reader; wakes coalesce without queuing more reads. */
export function startBeichenHistorySync(port: BeichenHistorySyncPort): {
  wake: () => void;
  dispose: () => void;
} {
  let disposed = false;
  let inFlight = false;
  let wakePending = false;
  let cancelTimer: (() => void) | undefined;
  const run = async () => {
    cancelTimer?.();
    cancelTimer = undefined;
    if (disposed || !port.isCurrent()) return;
    if (inFlight) {
      wakePending = true;
      return;
    }
    inFlight = true;
    try {
      await port.load();
    } catch {
      // Busy and transient reads are deferred, never reported as send failures.
    } finally {
      inFlight = false;
      if (!disposed && port.isCurrent()) {
        const delay = wakePending ? 0 : 5_000;
        wakePending = false;
        cancelTimer = port.schedule(() => void run(), delay);
      }
    }
  };
  void run();
  return {
    wake: () => void run(),
    dispose: () => {
      disposed = true;
      cancelTimer?.();
      cancelTimer = undefined;
    },
  };
}
export async function loadNewBeichenHistoryMessages(
  workspaceId: string,
  sessionId: string,
  lastSyncedMessageId: string | null,
  isCurrent: () => boolean,
  historyMessages: (
    workspaceId: string,
    sessionId: string,
    cursor: number | null,
  ) => Promise<BeichenConversationHistoryMessagesResult>,
  readBoundary?: () => string | null,
): Promise<ReadonlyArray<BeichenConversationHistoryMessage> | null> {
  let cursor: number | null = null;
  const messages: BeichenConversationHistoryMessage[] = [];
  while (isCurrent()) {
    const page = await historyMessages(workspaceId, sessionId, cursor);
    if (!isCurrent()) return null;
    messages.unshift(...page.messages);
    const boundary =
      readBoundary === undefined ? lastSyncedMessageId : readBoundary();
    // Only a successful durable read defines the boundary. Live UI rows do not.
    if (
      boundary === null ||
      page.messages.some((message) => message.message_id === boundary) ||
      page.next_cursor === null
    )
      return messages;
    if (cursor !== null && page.next_cursor >= cursor)
      throw new Error("beichen.conversation_history_response_invalid");
    cursor = page.next_cursor;
  }
  return null;
}
