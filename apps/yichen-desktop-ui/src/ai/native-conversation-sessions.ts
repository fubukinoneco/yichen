import {
  aiFloatingReducer,
  initialAiFloatingState,
  type AiFloatingAction,
  type AiFloatingState,
} from "./ai-floating-state.js";

export type NativeConversationSessions = ReadonlyMap<string, AiFloatingState>;

export function selectNativeConversation(
  current: AiFloatingState,
  sessions: NativeConversationSessions,
  sessionId: string | null,
): { aiFloating: AiFloatingState; aiSessions: NativeConversationSessions } {
  if (current.activeSessionId === sessionId) return { aiFloating: current, aiSessions: sessions };
  const next = new Map(sessions);
  if (current.activeSessionId !== null) next.set(current.activeSessionId, background(current));
  const restored = sessionId === null ? undefined : next.get(sessionId);
  if (sessionId !== null) next.delete(sessionId);
  const selected = restored ?? freshSession(current, sessionId);
  return { aiFloating: withShared(selected, current), aiSessions: next };
}

export function reduceNativeConversation(
  current: AiFloatingState,
  sessions: NativeConversationSessions,
  action: AiFloatingAction,
  composerSessionId?: string,
): { aiFloating: AiFloatingState; aiSessions: NativeConversationSessions } {
  let sessionId = composerSessionId;
  switch (action.type) {
    case "ai.request_started":
    case "ai.history_messages_loaded":
    case "ai.history_messages_synced":
      sessionId = action.sessionId;
      break;
    case "ai.terminal_delivery_received":
      sessionId = action.delivery.session_id;
      break;
    case "ai.conversation_update":
    case "ai.request_submit_failed": {
      const requestId = action.type === "ai.conversation_update" ? action.update.request_id : action.requestId;
      if (hasRequest(current, requestId)) break;
      sessionId = [...sessions].find(([, state]) => hasRequest(state, requestId))?.[0];
      if (sessionId === undefined) return { aiFloating: current, aiSessions: sessions };
      break;
    }
  }
  if (sessionId === undefined || sessionId === current.activeSessionId) {
    return { aiFloating: aiFloatingReducer(current, action), aiSessions: sessions };
  }
  const next = new Map(sessions);
  const result = aiFloatingReducer(next.get(sessionId) ?? freshSession(current, sessionId), action);
  next.set(sessionId, background(result));
  // A delivery is acknowledged only after reconciliation into its original
  // session, without selecting that session or replaying hidden voice output.
  return {
    aiFloating: result.terminalDeliveryAckIds.length === 0 ? current : {
      ...current,
      terminalDeliveryAckIds: [...new Set([...current.terminalDeliveryAckIds, ...result.terminalDeliveryAckIds])],
    },
    aiSessions: next,
  };
}

function hasRequest(state: AiFloatingState, id: string): boolean {
  return state.activeRequestId === id || state.pendingRequestIds.includes(id) ||
    state.lastRequestId === id || state.messages.some((message) => message.requestId === id);
}

function freshSession(shared: AiFloatingState, sessionId: string | null): AiFloatingState {
  return {
    ...withShared(initialAiFloatingState, shared),
    activeSessionId: sessionId,
    conversationView: sessionId === null ? "list" : "conversation",
    historyLoading: sessionId !== null,
    terminalDeliveryAckIds: [],
  };
}

function background(state: AiFloatingState): AiFloatingState {
  return { ...state, dropActive: false, pendingAutoPlayAudioAttachmentIds: [], terminalDeliveryAckIds: [] };
}

function withShared(state: AiFloatingState, shared: AiFloatingState): AiFloatingState {
  return {
    ...state,
    open: shared.open,
    rect: shared.rect,
    viewport: shared.viewport,
    assistantName: shared.assistantName,
    assistantAvatar: shared.assistantAvatar,
    historyScope: shared.historyScope,
    currentPageInfoEnabled: shared.currentPageInfoEnabled,
    terminalDeliveryAckIds: shared.terminalDeliveryAckIds,
  };
}
