import type {
  BeichenConversationHistoryListResult,
  BeichenConversationHistoryMessage,
  BeichenConversationHistoryMessagesResult,
  BeichenConversationHistorySession,
} from "../../../../.tmp/yichen-contracts/index.js";
import type { BeichenOutboundNotification } from "./runtime-events.js";

export type BeichenOutboundHistoryPort = Readonly<{
  historySessions: (
    workspaceId: string,
  ) => Promise<BeichenConversationHistoryListResult>;
  historyMessages: (
    workspaceId: string,
    sessionId: string,
  ) => Promise<BeichenConversationHistoryMessagesResult>;
}>;

export type PersistedBeichenOutboundMessage = Readonly<{
  session: BeichenConversationHistorySession;
  message: BeichenConversationHistoryMessage;
}>;

/**
 * Treats the native event as a wake-up hint only. The durable conversation
 * history remains authoritative for both content and assistant authorship.
 */
export async function loadPersistedBeichenOutboundMessage(
  notification: BeichenOutboundNotification,
  workspaceId: string,
  port: BeichenOutboundHistoryPort,
): Promise<PersistedBeichenOutboundMessage | null> {
  const sessions = await port.historySessions(workspaceId);
  const session = sessions.sessions.find(
    (candidate) => candidate.session_id === notification.session_id,
  );
  if (session === undefined) return null;

  const messages = await port.historyMessages(
    workspaceId,
    notification.session_id,
  );
  const requestId = notification.intent_id ?? notification.response_id;
  const expectedMessageId = `${requestId}:assistant`;
  const message = messages.messages.find(
    (candidate) =>
      candidate.message_id === expectedMessageId &&
      candidate.request_id === requestId &&
      candidate.session_id === notification.session_id &&
      candidate.role === "assistant",
  );
  return message === undefined ? null : { session, message };
}
