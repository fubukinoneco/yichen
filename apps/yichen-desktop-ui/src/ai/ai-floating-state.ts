import type {
  BeichenConversationTerminalDelivery,
  BeichenConversationUpdate,
} from "../../../../.tmp/yichen-contracts/index.js";
import {
  isConversationAttachmentMetadata,
  type ConversationAttachmentMetadataV1,
} from "../platform/conversation-content.js";
import {
  clampWindowRect,
  normalizeWindowViewport,
  type WindowRect,
  type WindowViewport,
} from "../windows/window-state.js";
import { containsInteractionQuestion, interactionQuestionText } from "./conversation-interaction-text.js";
import type { NativeVisibleText } from "./native-conversation-visible-text.js";

export const AI_FLOATING_MIN_WIDTH = 360;
export const AI_FLOATING_MIN_HEIGHT = 320;
export const AI_ATTACHMENT_MAX_COUNT = 16;
const AI_FLOATING_DEFAULT_MARGIN = 16;
const AI_FLOATING_DEFAULT_SIZE = { width: 420, height: 540 } as const;

export function hasAiAttachmentCapacity(
  pendingCount: number,
  incomingCount: number,
): boolean {
  return (
    Number.isInteger(pendingCount) &&
    Number.isInteger(incomingCount) &&
    pendingCount >= 0 &&
    incomingCount > 0 &&
    pendingCount + incomingCount <= AI_ATTACHMENT_MAX_COUNT
  );
}

export type AiAttachmentMediaKind = "image" | "audio" | "video" | "file";
export type AiAttachmentCapability = "save_as" | "favorite" | "preview" | "local_borrowed_read_only";

export type AiConversationAttachment = Readonly<{
  attachmentId: string;
  transferId: string;
  displayName: string;
  mediaKind: AiAttachmentMediaKind;
  mimeType: string | null;
  sizeBytes: number;
  temporary: boolean;
  capabilities: ReadonlyArray<AiAttachmentCapability>;
  metadata?: ConversationAttachmentMetadataV1;
  nativeHistoryPreview?: true;
}>;

export type AiFloatingState = Readonly<{
  open: boolean;
  rect: WindowRect;
  viewport: WindowViewport;
  draft: string;
  pendingAttachments: ReadonlyArray<AiConversationAttachment>;
  restoredAttachmentIds: ReadonlyArray<string>;
  stagingAttachments: boolean;
  dropActive: boolean;
  messages: ReadonlyArray<AiConversationMessage>;
  cotEnabled: boolean;
  cotTruncated: boolean;
  appliedConversationUpdates: ReadonlyArray<
    Readonly<{
      requestId: string;
      key: string;
    }>
  >;
  terminalDeliveryAckIds: ReadonlyArray<string>;
  activeRequestId: string | null;
  lastRequestId: string | null;
  pendingRequestIds: ReadonlyArray<string>;
  pendingAutoPlayAudioAttachmentIds: ReadonlyArray<string>;
  statusText: string | null;
  errorCode: string | null;
  errorRequestId: string | null;
  historyScope: string | null;
  currentPageInfoEnabled: boolean;
  conversationView: "list" | "conversation";
  conversations: ReadonlyArray<AiConversationSummary>;
  conversationsCursor: number | null;
  activeSessionId: string | null;
  messagesCursor: number | null;
  historyLoading: boolean;
  historyRetryCode: string | null;
  progressItems: ReadonlyArray<AiConversationProgress>;
  pendingInteraction: AiConversationInteraction | null;
  interactionResponseRequestId: string | null;
  requestInteractions: ReadonlyArray<AiRequestInteraction>;
  resumedInteractionKeys: ReadonlyArray<string>;
  assistantName: string;
  assistantAvatar: string | null;
}>;

export type AiConversationSummary = Readonly<{
  sessionId: string;
  title: string;
  preview: string;
  updatedAtUnixMs: number;
  messageCount: number;
}>;

export type AiConversationProgress = Readonly<{
  id: string;
  kind: "status" | "thinking" | "tool_call" | "tool_result";
  state: "running" | "completed" | "failed";
  cancelled?: true;
  label: string;
  detail: string | null;
  subagentTask?: string | null;
  reasoning?: AiConversationReasoning | null;
}>;

export type AiConversationReasoning = Readonly<{
  text: string;
  invocation_id: string;
  scope: "reply" | "tool_round";
  tool_call_ids: ReadonlyArray<string>;
  observed_at_unix_ms: number;
  truncated: boolean;
}>;

export type AiConversationInteraction = Readonly<{
  runId: string;
  interactionId: string;
  kind: "input" | "confirmation";
  prompt: string;
  subject: string | null;
  options?: ReadonlyArray<string>;
  expectedFormat: Readonly<Record<string, unknown>> | null;
  expiresAtUnixMs: number | null;
  metadata: Readonly<Record<string, unknown>>;
}>;

export type AiConversationInteractionTarget = Pick<AiConversationInteraction, "runId" | "interactionId">;

export const AI_INTERACTION_FEEDBACK_MAX_LENGTH = 1024;

type AiRequestInteraction = Readonly<{
  requestId: string;
  interaction: AiConversationInteraction;
  responseRequestId: string | null;
  expired?: boolean;
}>;

export type AiConversationSubagent = Readonly<{
  id: string;
  toolName: string;
  task: string | null;
  state: "running" | "completed" | "failed";
}>;

export type AiConversationBlock =
  | Readonly<{ kind: "text"; text: string }>
  | Readonly<{ kind: "attachment"; attachment: AiConversationAttachment }>
  | Readonly<{ kind: "progress"; progress: AiConversationProgress }>
  | Readonly<{ kind: "subagent"; subagent: AiConversationSubagent }>;

export type AiConversationMessage = Readonly<{
  id: string;
  requestId: string;
  role: "user" | "assistant" | "system";
  blocks: ReadonlyArray<AiConversationBlock>;
  attachments: ReadonlyArray<AiConversationAttachment>;
  nativePublicBody?: true;
  createdAtUnixMs?: number;
  errorCode?: string | null;
}>;

export type AiFloatingAction =
  | Readonly<{ type: "ai.toggle" }>
  | Readonly<{ type: "ai.open" }>
  | Readonly<{ type: "ai.close" }>
  | Readonly<{ type: "ai.move"; x: number; y: number }>
  | Readonly<{ type: "ai.resize"; rect: WindowRect }>
  | Readonly<{ type: "ai.viewport_changed"; viewport: WindowViewport }>
  | Readonly<{ type: "ai.draft_changed"; value: string }>
  | Readonly<{ type: "ai.expression_follow_up"; scope: string; sessionId: string; summary: string }>
  | Readonly<{ type: "ai.drop_active_changed"; active: boolean }>
  | Readonly<{ type: "ai.history_scope_changed"; scope: string | null }>
  | Readonly<{ type: "ai.current_page_info_changed"; enabled: boolean }>
  | Readonly<{ type: "ai.interaction_clock_changed"; nowUnixMs: number }>
  | Readonly<{ type: "ai.history_loading"; retryCode?: string }>
  | Readonly<{
      type: "ai.history_sessions_loaded";
      conversations: ReadonlyArray<AiConversationSummary>;
      nextCursor: number | null;
      append: boolean;
    }>
  | Readonly<{
      type: "ai.history_session_opened";
      sessionId: string;
    }>
  | Readonly<{
      type: "ai.history_messages_loaded";
      sessionId: string;
      messages: ReadonlyArray<AiConversationMessage>;
      nextCursor: number | null;
      prepend: boolean;
      cotEnabled?: boolean;
      cotTruncated?: boolean;
    }>
  | Readonly<{
      type: "ai.history_messages_synced";
      sessionId: string;
      messages: ReadonlyArray<AiConversationMessage>;
      cotEnabled?: boolean;
      cotTruncated?: boolean;
    }>
  | Readonly<{
      type: "ai.outbound_conversation_refreshed";
      conversation: AiConversationSummary;
      sessionId: string;
      message: AiConversationMessage;
    }>
  | Readonly<{ type: "ai.history_back" }>
  | Readonly<{ type: "ai.history_failed"; code: string }>
  | Readonly<{ type: "ai.repair_mode_entered" }>
  | Readonly<{ type: "ai.attachments_staging_started" }>
  | Readonly<{
      type: "ai.attachments_staged";
      attachments: ReadonlyArray<AiConversationAttachment>;
    }>
  | Readonly<{ type: "ai.attachments_stage_failed"; code: string }>
  | Readonly<{ type: "ai.attachment_save_failed"; code: string }>
  | Readonly<{ type: "ai.attachment_discard_failed"; code: string }>
  | Readonly<{ type: "ai.attachment_removed"; attachmentId: string }>
  | Readonly<{
      type: "ai.audio_autoplay_consumed";
      attachmentId: string;
    }>
  | Readonly<{ type: "ai.audio_autoplay_cleared" }>
  | Readonly<{ type: "ai.voice_playback_recovered" }>
  | Readonly<{
      type: "ai.request_started";
      requestId: string;
      sessionId: string;
      text: string;
      attachments: ReadonlyArray<AiConversationAttachment>;
      preserveComposer?: boolean;
      interactionId?: string;
      createdAtUnixMs?: number;
    }>
  | Readonly<{ type: "ai.request_failed"; code: string }>
  | Readonly<{
      type: "ai.request_submit_failed";
      requestId: string;
      code: string;
      preserveComposer?: boolean;
      silent?: boolean;
    }>
  | Readonly<{
      type: "ai.conversation_update";
      update: BeichenConversationUpdate;
      createdAtUnixMs?: number;
    }>
  | Readonly<{
      type: "ai.terminal_delivery_received";
      delivery: BeichenConversationTerminalDelivery;
    }>
  | Readonly<{
      type: "ai.terminal_delivery_acknowledged" | "ai.terminal_delivery_not_pending";
      deliveryId: string;
    }>
  | Readonly<{
      type: "ai.appearance_loaded";
      name: string;
      avatar: string | null;
    }>;

export const initialAiFloatingState: AiFloatingState = {
  open: false,
  rect: defaultAiFloatingRect({ width: 960, height: 640 }),
  viewport: { width: 960, height: 640 },
  draft: "",
  pendingAttachments: [],
  restoredAttachmentIds: [],
  stagingAttachments: false,
  dropActive: false,
  messages: [],
  cotEnabled: false,
  cotTruncated: false,
  appliedConversationUpdates: [],
  terminalDeliveryAckIds: [],
  activeRequestId: null,
  lastRequestId: null,
  pendingRequestIds: [],
  pendingAutoPlayAudioAttachmentIds: [],
  statusText: null,
  errorCode: null,
  errorRequestId: null,
  historyScope: null,
  currentPageInfoEnabled: false,
  conversationView: "list",
  conversations: [],
  conversationsCursor: null,
  activeSessionId: null,
  messagesCursor: null,
  historyLoading: false,
  historyRetryCode: null,
  progressItems: [],
  pendingInteraction: null,
  interactionResponseRequestId: null,
  requestInteractions: [],
  resumedInteractionKeys: [],
  assistantName: "北辰中枢",
  assistantAvatar: null,
};

export function aiFloatingReducer(
  state: AiFloatingState,
  action: AiFloatingAction,
): AiFloatingState {
  return projectRequestInteractions(reduceAiFloatingAction(state, action));
}

function reduceAiFloatingAction(
  state: AiFloatingState,
  action: AiFloatingAction,
): AiFloatingState {
  if (
    (action.type === "ai.history_messages_loaded" ||
      action.type === "ai.history_messages_synced") &&
    state.activeSessionId === action.sessionId &&
    action.cotEnabled !== undefined
  ) {
    state = setCotVisibility(state, action.cotEnabled);
    const cotTruncated = action.cotEnabled && (action.cotTruncated ?? false);
    if (cotTruncated !== state.cotTruncated) state = { ...state, cotTruncated };
  }
  if (
    action.type === "ai.history_messages_loaded" ||
    action.type === "ai.history_messages_synced"
  ) {
    const messages = state.cotEnabled
      ? action.messages
      : withoutMessageReasoning(action.messages);
    if (state.activeSessionId === action.sessionId && state.cotEnabled) {
      const supplemented = mergeHistoryReasoning(state.messages, messages);
      if (supplemented !== state.messages)
        state = { ...state, messages: supplemented };
    }
    action = { ...action, messages };
  }
  switch (action.type) {
    case "ai.toggle":
      return {
        ...state,
        open: !state.open,
        dropActive: false,
        rect: clampAiRect(state.rect, state.viewport),
      };
    case "ai.open":
      return state.open
        ? state
        : {
            ...state,
            open: true,
            dropActive: false,
            rect: clampAiRect(state.rect, state.viewport),
          };
    case "ai.close":
      return state.open ? { ...state, open: false, dropActive: false } : state;
    case "ai.move":
      return {
        ...state,
        rect: clampAiRect(
          { ...state.rect, x: action.x, y: action.y },
          state.viewport,
        ),
      };
    case "ai.resize":
      return { ...state, rect: clampAiRect(action.rect, state.viewport) };
    case "ai.viewport_changed": {
      const viewport = normalizeWindowViewport(action.viewport);
      const followsDefaultAnchor = sameRect(
        state.rect,
        defaultAiFloatingRect(state.viewport),
      );
      return {
        ...state,
        viewport,
        rect: followsDefaultAnchor
          ? defaultAiFloatingRect(viewport)
          : clampAiRect(state.rect, viewport),
      };
    }
    case "ai.draft_changed":
      return { ...state, draft: action.value, errorCode: null };
    case "ai.expression_follow_up": {
      if (state.historyScope !== action.scope || state.activeSessionId !== action.sessionId ||
          state.conversationView !== "conversation" || state.pendingInteraction !== null ||
          state.interactionResponseRequestId !== null) return state;
      const summary = action.summary.trim();
      if (summary === "") return state;
      const separator = state.draft === "" || state.draft.endsWith("\n\n") ? "" : state.draft.endsWith("\n") ? "\n" : "\n\n";
      return { ...state, draft: state.draft + separator + summary };
    }
    case "ai.drop_active_changed":
      return state.dropActive === action.active
        ? state
        : { ...state, dropActive: action.active };
    case "ai.history_scope_changed":
      if (state.historyScope === action.scope) return state;
      return {
        ...state,
        historyScope: action.scope,
        currentPageInfoEnabled: false,
        conversationView: "list",
        conversations: [],
        conversationsCursor: null,
        activeSessionId: null,
        messages: [],
        appliedConversationUpdates: [],
        messagesCursor: null,
        progressItems: [],
        pendingInteraction: null,
        interactionResponseRequestId: null,
        requestInteractions: [],
        resumedInteractionKeys: [],
        historyLoading: false,
        historyRetryCode: null,
        activeRequestId: null,
        lastRequestId: null,
        pendingRequestIds: [],
        pendingAutoPlayAudioAttachmentIds: [],
        statusText: null,
        errorCode: null,
        pendingAttachments: [],
        restoredAttachmentIds: [],
        stagingAttachments: false,
        dropActive: false,
      };
    case "ai.current_page_info_changed":
      return state.currentPageInfoEnabled === action.enabled
        ? state
        : { ...state, currentPageInfoEnabled: action.enabled };
    case "ai.interaction_clock_changed": {
      if (!Number.isSafeInteger(action.nowUnixMs) || action.nowUnixMs <= 0)
        return state;
      let changed = false;
      const requestInteractions = state.requestInteractions.map((item) => {
        const expiresAt = item.interaction.expiresAtUnixMs;
        if (item.expired || expiresAt === null || expiresAt > action.nowUnixMs)
          return item;
        changed = true;
        return { ...item, expired: true };
      });
      return changed ? { ...state, requestInteractions } : state;
    }
    case "ai.history_loading":
      return {
        ...state,
        historyLoading: true,
        historyRetryCode: action.retryCode ?? null,
        errorCode: action.retryCode ? state.errorCode : null,
      };
    case "ai.history_sessions_loaded":
      return {
        ...state,
        conversations: action.append
          ? mergeConversationSummaries(
              state.conversations,
              action.conversations,
            )
          : action.conversations,
        conversationsCursor: action.nextCursor,
        historyLoading: false,
        historyRetryCode: null,
        errorCode: null,
      };
    case "ai.history_session_opened":
      if (state.pendingRequestIds.length > 0) return state;
      return {
        ...state,
        conversationView: "conversation",
        activeSessionId: action.sessionId,
        messages: [],
        appliedConversationUpdates: [],
        messagesCursor: null,
        progressItems: [],
        pendingInteraction: null,
        interactionResponseRequestId: null,
        requestInteractions: [],
        resumedInteractionKeys: [],
        lastRequestId: null,
        historyLoading: true,
        historyRetryCode: null,
        pendingAutoPlayAudioAttachmentIds: [],
        errorCode: null,
      };
    case "ai.history_messages_loaded":
      if (state.activeSessionId !== action.sessionId) return state;
      return {
        ...state,
        messages: action.prepend
          ? mergeConversationMessages(action.messages, state.messages)
          : state.pendingRequestIds.length > 0 ||
              state.appliedConversationUpdates.length > 0
            ? mergeSyncedHistoryMessages(
                state.messages,
                action.messages,
                state.pendingRequestIds,
              )
            : action.messages,
        messagesCursor: action.nextCursor,
        historyLoading: false,
        historyRetryCode: null,
        pendingAutoPlayAudioAttachmentIds: [],
        errorCode: null,
      };
    case "ai.history_messages_synced": {
      if (state.activeSessionId !== action.sessionId) return state;
      const messages = mergeSyncedHistoryMessages(
        state.messages,
        action.messages,
        state.pendingRequestIds,
      );
      return messages === state.messages ? state : { ...state, messages };
    }
    case "ai.outbound_conversation_refreshed": {
      const conversations = mergeConversationSummaries(state.conversations, [
        action.conversation,
      ]);
      if (state.activeSessionId !== action.sessionId) {
        return { ...state, conversations };
      }
      return {
        ...state,
        conversations,
        messages: state.messages.some(
          (message) => message.id === action.message.id,
        )
          ? state.messages.map((message) =>
              message.id === action.message.id ? action.message : message,
            )
          : mergeSyncedHistoryMessages(
              state.messages,
              [action.message],
              state.pendingRequestIds,
            ),
      };
    }
    case "ai.history_back":
      if (state.pendingRequestIds.length > 0) return state;
      return {
        ...state,
        conversationView: "list",
        activeSessionId: null,
        historyLoading: false,
        historyRetryCode: null,
        messages: [],
        appliedConversationUpdates: [],
        messagesCursor: null,
        progressItems: [],
        pendingInteraction: null,
        interactionResponseRequestId: null,
        requestInteractions: [],
        resumedInteractionKeys: [],
        lastRequestId: null,
        pendingAutoPlayAudioAttachmentIds: [],
        statusText: null,
        errorCode: null,
      };
    case "ai.history_failed":
      return {
        ...state,
        historyLoading: false,
        historyRetryCode: null,
        errorCode: action.code,
        errorRequestId: null,
      };
    case "ai.repair_mode_entered":
      return {
        ...state,
        pendingAttachments: [],
        restoredAttachmentIds: [],
        stagingAttachments: false,
        dropActive: false,
        activeRequestId: null,
        lastRequestId: null,
        pendingRequestIds: [],
        pendingAutoPlayAudioAttachmentIds: [],
        statusText: null,
        progressItems: [],
        pendingInteraction: null,
        interactionResponseRequestId: null,
        requestInteractions: [],
        resumedInteractionKeys: [],
      };
    case "ai.attachments_staging_started":
      return {
        ...state,
        stagingAttachments: true,
        dropActive: false,
        errorCode: null,
      };
    case "ai.attachments_staged": {
      const pendingAttachments = mergeAttachments(
        state.pendingAttachments,
        action.attachments,
      );
      if (pendingAttachments.length > AI_ATTACHMENT_MAX_COUNT) {
        return {
          ...state,
          stagingAttachments: false,
          dropActive: false,
          errorCode: "beichen.attachment_limit_exceeded",
          errorRequestId: null,
        };
      }
      return {
        ...state,
        pendingAttachments,
        stagingAttachments: false,
        dropActive: false,
        errorCode: null,
      };
    }
    case "ai.attachments_stage_failed":
      return {
        ...state,
        stagingAttachments: false,
        dropActive: false,
        errorCode: action.code,
        errorRequestId: null,
      };
    case "ai.attachment_save_failed":
    case "ai.attachment_discard_failed":
      return { ...state, errorCode: action.code, errorRequestId: null };
    case "ai.attachment_removed":
      return {
        ...state,
        pendingAttachments: state.pendingAttachments.filter(
          (attachment) => attachment.attachmentId !== action.attachmentId,
        ),
        restoredAttachmentIds: state.restoredAttachmentIds.filter(
          (id) => id !== action.attachmentId,
        ),
      };
    case "ai.audio_autoplay_consumed":
      return {
        ...state,
        pendingAutoPlayAudioAttachmentIds:
          state.pendingAutoPlayAudioAttachmentIds.filter(
            (id) => id !== action.attachmentId,
          ),
      };
    case "ai.audio_autoplay_cleared":
      return { ...state, pendingAutoPlayAudioAttachmentIds: [] };
    case "ai.voice_playback_recovered":
      return state.errorCode === "beichen.voice_playback_failed" && state.errorRequestId === null
        ? { ...state, errorCode: null }
        : state;
    case "ai.request_started": {
      const pendingRequestIds = state.pendingRequestIds.includes(
        action.requestId,
      )
        ? state.pendingRequestIds
        : [...state.pendingRequestIds, action.requestId];
      return {
        ...state,
        conversationView: "conversation",
        activeSessionId: action.sessionId,
        draft: action.preserveComposer ? state.draft : "",
        pendingAttachments: action.preserveComposer ? state.pendingAttachments : [],
        restoredAttachmentIds: action.preserveComposer ? state.restoredAttachmentIds : [],
        messages: [
          ...state.messages,
          {
            id: `${action.requestId}:user`,
            requestId: action.requestId,
            role: "user",
            blocks: [{ kind: "text", text: action.text }],
            attachments: action.attachments,
            ...(action.createdAtUnixMs === undefined
              ? {}
              : { createdAtUnixMs: action.createdAtUnixMs }),
          },
        ],
        pendingRequestIds,
        lastRequestId: action.requestId,
        requestInteractions: state.requestInteractions.map((item) =>
          item.interaction.interactionId === action.interactionId
            ? { ...item, responseRequestId: action.requestId }
            : item,
        ),
        interactionResponseRequestId:
          action.interactionId === undefined
            ? state.interactionResponseRequestId
            : action.requestId,
        statusText:
          state.activeRequestId === null
            ? "消息已进入队列"
            : `正在处理，另有 ${pendingRequestIds.length - 1} 条消息排队`,
        errorCode: null,
        progressItems:
          state.activeRequestId === null ? [] : state.progressItems,
      };
    }
    case "ai.request_failed":
      return {
        ...state,
        errorCode: action.code,
        errorRequestId: null,
      };
    case "ai.request_submit_failed":
      return restoreRejectedSubmission(state, action);
    case "ai.conversation_update":
      return reduceConversationUpdate(
        state,
        action.update,
        action.createdAtUnixMs,
      );
    case "ai.terminal_delivery_received":
      return reduceTerminalDelivery(state, action.delivery);
    case "ai.terminal_delivery_acknowledged":
    case "ai.terminal_delivery_not_pending":
      if (!state.terminalDeliveryAckIds.includes(action.deliveryId)) return state;
      return {
        ...state,
        terminalDeliveryAckIds: state.terminalDeliveryAckIds.filter(
          (deliveryId) => deliveryId !== action.deliveryId,
        ),
      };
    case "ai.appearance_loaded":
      return {
        ...state,
        assistantName:
          action.name.trim().length > 0 ? action.name.trim() : "北辰中枢",
        assistantAvatar: action.avatar,
      };
  }
}

export function pendingNativeVoiceReplies(
  state: Pick<AiFloatingState, "messages" | "pendingAutoPlayAudioAttachmentIds">,
  interruptions: ReadonlyMap<string, string>,
): ReadonlyArray<Readonly<{ attachment: AiConversationAttachment; interruptPlaybackId?: string }>> {
  const byAttachment = new Map<string, { attachment: AiConversationAttachment; interruptPlaybackId?: string }>();
  const firstAudioSeen = new Set<string>();
  for (const message of state.messages) {
    if (message.role !== "assistant") continue;
    for (const attachment of message.attachments) {
      if (attachment.mediaKind !== "audio") continue;
      const target = firstAudioSeen.has(message.requestId) ? undefined : interruptions.get(message.requestId);
      firstAudioSeen.add(message.requestId);
      byAttachment.set(attachment.attachmentId, target === undefined ? { attachment } : { attachment, interruptPlaybackId: target });
    }
  }
  return state.pendingAutoPlayAudioAttachmentIds.flatMap((id) => byAttachment.get(id) ?? []);
}

function reduceTerminalDelivery(
  state: AiFloatingState,
  delivery: BeichenConversationTerminalDelivery,
): AiFloatingState {
  if (
    state.activeSessionId !== null &&
    state.activeSessionId !== delivery.session_id
  ) {
    return state;
  }
  const requestId = delivery.delivery_id;
  let reconstructed = aiFloatingReducer(
    { ...initialAiFloatingState, cotEnabled: state.cotEnabled },
    {
      type: "ai.request_started",
      requestId,
      sessionId: delivery.session_id,
      text: delivery.user_text,
      attachments: normalizeWireAttachments(delivery.attachments),
      createdAtUnixMs: delivery.created_at_unix_ms,
    },
  );
  for (const update of delivery.updates) {
    reconstructed = reduceConversationUpdate(reconstructed, update);
  }
  const reconciled = reconcileTerminalUpdates(state, delivery, reconstructed);
  const messages = confirmNativePublicBody(reconciled.messages, reconstructed.messages, delivery);
  const mayChangeForeground = requestMayChangeForeground(state, requestId);
  let requestInteractions = state.requestInteractions;
  let resumedInteractionKeys = state.resumedInteractionKeys;
  if (
    delivery.updates.some(
      (update) => update.request_id === requestId && update.kind === "started",
    )
  ) {
    resumedInteractionKeys = [
      ...resumedInteractionKeys,
      ...requestInteractions
        .filter((item) => item.responseRequestId === requestId)
        .map((item) => interactionKey(item.interaction)),
    ];
    requestInteractions = requestInteractions.filter(
      (item) => item.responseRequestId !== requestId,
    );
  } else if (
    delivery.updates.some(
      (update) =>
        update.request_id === requestId &&
        (update.kind === "failed" || update.kind === "cancelled"),
    )
  ) {
    requestInteractions = releaseInteractionResponse(
      requestInteractions,
      requestId,
    );
  }
  for (const pending of reconstructed.requestInteractions) {
    requestInteractions = mergeRequestInteraction(
      requestInteractions,
      pending,
      resumedInteractionKeys,
    );
  }
  return {
    ...state,
    conversationView: "conversation",
    activeSessionId: delivery.session_id,
    messages,
    cotEnabled: reconciled.cotEnabled,
    cotTruncated: reconciled.cotTruncated,
    appliedConversationUpdates: reconciled.appliedConversationUpdates,
    lastRequestId: state.lastRequestId ?? requestId,
    requestInteractions,
    resumedInteractionKeys,
    pendingInteraction:
      requestInteractions.length === 0 ? null : state.pendingInteraction,
    interactionResponseRequestId:
      requestInteractions.length === 0
        ? null
        : state.interactionResponseRequestId,
    activeRequestId:
      state.activeRequestId === requestId ? null : state.activeRequestId,
    pendingRequestIds: state.pendingRequestIds.filter(
      (pendingRequestId) => pendingRequestId !== requestId,
    ),
    pendingAutoPlayAudioAttachmentIds: [
      ...state.pendingAutoPlayAudioAttachmentIds,
      ...reconstructed.pendingAutoPlayAudioAttachmentIds.filter(
        (id) =>
          !state.pendingAutoPlayAudioAttachmentIds.includes(id) &&
          !state.messages.some((message) =>
            message.attachments.some(
              (attachment) => attachment.attachmentId === id,
            ),
          ),
      ),
    ],
    statusText: mayChangeForeground
      ? reconstructed.statusText
      : state.statusText,
    errorCode:
      mayChangeForeground &&
      (reconstructed.errorCode !== null ||
        requestMayClearError(state, requestId))
        ? reconstructed.errorCode
        : state.errorCode,
    errorRequestId:
      mayChangeForeground &&
      (reconstructed.errorCode !== null ||
        requestMayClearError(state, requestId))
        ? reconstructed.errorRequestId
        : state.errorRequestId,
    progressItems: mayChangeForeground
      ? reconstructed.progressItems
      : state.progressItems,
    terminalDeliveryAckIds: state.terminalDeliveryAckIds.includes(requestId)
      ? state.terminalDeliveryAckIds
      : [...state.terminalDeliveryAckIds, requestId],
  };
}

function confirmNativePublicBody(
  messages: ReadonlyArray<AiConversationMessage>,
  reconstructed: ReadonlyArray<AiConversationMessage>,
  delivery: BeichenConversationTerminalDelivery,
): ReadonlyArray<AiConversationMessage> {
  const terminal = delivery.updates.at(-1);
  if (terminal?.kind !== "completed" || terminal.completion_reason != null) return messages;
  let sequence = -1;
  for (const update of delivery.updates) {
    if (update.request_id !== delivery.delivery_id || update.kind === "interaction" ||
        update.kind === "failed" || update.kind === "cancelled") return messages;
    if (update.sidecar_sequence === null) {
      if (update.kind === "delta") return messages;
    } else {
      if (update.sidecar_sequence <= sequence) return messages;
      sequence = update.sidecar_sequence;
    }
  }

  const isReply = (message: AiConversationMessage) =>
    message.requestId === delivery.delivery_id && message.role === "assistant" && message.errorCode == null;
  const orderedBody = (rows: ReadonlyArray<AiConversationMessage>) => rows.filter(isReply).flatMap((message) =>
    message.blocks.filter((block) => block.kind === "text" || block.kind === "attachment"));
  const expected = orderedBody(reconstructed);
  const actual = orderedBody(messages);
  // The terminal receipt, not the live delta event, establishes the complete public body.
  // Ignore debug/progress differences but never compare joined fragments as one text block.
  if (actual.length !== expected.length || !actual.some((block) => block.kind === "text") ||
      !actual.every((block, index) => {
        const other = expected[index];
        return block.kind === "text"
          ? other?.kind === "text" && block.text === other.text
          : other?.kind === "attachment" && block.attachment.attachmentId === other.attachment.attachmentId;
      })) return messages;
  return messages.map((message) => isReply(message) && message.nativePublicBody !== true &&
    message.blocks.some((block) => block.kind === "text") ? { ...message, nativePublicBody: true } : message);
}

function reconcileTerminalUpdates(
  state: AiFloatingState,
  delivery: BeichenConversationTerminalDelivery,
  reconstructed: AiFloatingState,
): AiFloatingState {
  const requestId = delivery.delivery_id;
  const existing = state.messages.filter(
    (message) => message.requestId === requestId,
  );
  let reconciled = state;
  if (!existing.some((message) => message.role === "user")) {
    const user = reconstructed.messages.find(
      (message) => message.role === "user",
    );
    if (user !== undefined) {
      const firstAssistant = state.messages.findIndex(
        (message) => message.requestId === requestId,
      );
      const insertAt =
        firstAssistant < 0 ? state.messages.length : firstAssistant;
      reconciled = {
        ...state,
        messages: [
          ...state.messages.slice(0, insertAt),
          user,
          ...state.messages.slice(insertAt),
        ],
      };
    }
  }
  const seenCounts = new Map<string, number>();
  for (const item of state.appliedConversationUpdates) {
    if (item.requestId === requestId) {
      seenCounts.set(item.key, (seenCounts.get(item.key) ?? 0) + 1);
    }
  }
  const ordered = repairNumberedTerminalOrder(reconciled, requestId, delivery.updates, reconstructed, seenCounts);
  if (ordered !== null) return ordered;
  // History has request-level content, not the live event ledger. Consume only
  // output already represented there; live fragments are never reconstructed.
  let historicalText =
    seenCounts.size === 0
      ? existing
          .filter((message) => message.role === "assistant")
          .map(messageText)
          .join("")
      : "";
  for (const update of delivery.updates) {
    if (update.request_id !== requestId) continue;
    const key = conversationUpdateKey(update);
    const count = seenCounts.get(key) ?? 0;
    if (count > 0) {
      seenCounts.set(key, count - 1);
      continue;
    }
    const text = update.kind === "delta" ? (update.text ?? "") : "";
    const historicalDelta = text.length > 0 && historicalText.startsWith(text);
    if (historicalDelta) historicalText = historicalText.slice(text.length);
    if (update.kind === "interaction") {
      const interaction = normalizeWireInteraction(update.interaction);
      if (interaction !== null) {
        const question = interactionQuestionText(interaction);
        const prefix = historicalText.startsWith(`\n\n${question}`) ? `\n\n${question}` : question;
        if (historicalText.startsWith(prefix)) historicalText = historicalText.slice(prefix.length);
      }
    }
    const progress = update.progress;
    const existingProgress =
      progress == null
        ? undefined
        : existing
            .flatMap((message) => message.blocks)
            .find((block) =>
              block.kind === "progress"
                ? block.progress.id === progress.item_id
                : block.kind === "subagent" &&
                  block.subagent.id === progress.item_id,
            );
    const historicalProgress =
      seenCounts.size === 0 &&
      existingProgress !== undefined &&
      (progress?.state === "running" ||
        (existingProgress.kind === "progress"
          ? existingProgress.progress.state
          : existingProgress.kind === "subagent"
            ? existingProgress.subagent.state
            : "running") !== "running");
    if (historicalDelta || historicalProgress) {
      reconciled = {
        ...reconciled,
        appliedConversationUpdates: [
          ...reconciled.appliedConversationUpdates,
          { requestId, key },
        ],
      };
    } else {
      reconciled = reduceConversationUpdate(
        reconciled,
        update,
        undefined,
        true,
      );
    }
  }
  const terminal = delivery.updates
    .filter(
      (update) =>
        update.request_id === requestId &&
        ["completed", "failed", "cancelled", "interaction"].includes(
          update.kind,
        ),
    )
    .at(-1);
  if (terminal !== undefined) {
    reconciled = {
      ...reconciled,
      messages: finishMessageProgress(
        reconciled.messages,
        requestId,
        terminal.kind === "failed" || terminal.kind === "cancelled" ? terminal.kind : "completed",
      ),
    };
  }
  return reconciled;
}

function repairNumberedTerminalOrder(
  state: AiFloatingState,
  requestId: string,
  updates: readonly BeichenConversationUpdate[],
  reconstructed: AiFloatingState,
  seen: ReadonlyMap<string, number>,
): AiFloatingState | null {
  const remaining = new Map(seen);
  const receiptKeys = new Set<string>();
  let previousSequence = -1;
  let unseenNumbered = false;
  let outOfOrder = false;
  for (const update of updates) {
    if (update.request_id !== requestId) return null;
    const key = conversationUpdateKey(update);
    const count = remaining.get(key) ?? 0;
    if (count > 0) remaining.set(key, count - 1);
    if (update.sidecar_sequence !== null) {
      if (update.sidecar_sequence <= previousSequence) return null;
      previousSequence = update.sidecar_sequence;
      receiptKeys.add(key);
      if (count === 0) unseenNumbered = true;
      else if (unseenNumbered) outOfOrder = true;
    }
  }
  if ([...remaining.values()].some((count) => count !== 0)) return null;
  let priorLiveSequence = -1;
  for (const update of state.appliedConversationUpdates) {
    if (update.requestId !== requestId || !receiptKeys.has(update.key)) continue;
    const sequence = Number(update.key.slice("sequence:".length));
    if (sequence < priorLiveSequence) outOfOrder = true;
    priorLiveSequence = sequence;
  }
  if (!outOfOrder) return null;

  // A complete receipt is authoritative for this request, not for other turns.
  const ofRequest = (message: AiConversationMessage) => message.requestId === requestId && message.role === "assistant";
  const confirmed = reconstructed.messages.filter(ofRequest);
  const first = state.messages.findIndex(ofRequest);
  if (first < 0 || confirmed.length === 0) return null;
  return {
    ...state,
    messages: state.messages.flatMap((message, index) =>
      index === first ? confirmed : ofRequest(message) ? [] : [message]),
    appliedConversationUpdates: [
      ...state.appliedConversationUpdates.filter((item) => item.requestId !== requestId),
      ...reconstructed.appliedConversationUpdates.filter((item) => item.requestId === requestId),
    ],
  };
}

export function defaultAiFloatingRect(viewport: WindowViewport): WindowRect {
  const normalized = normalizeWindowViewport(viewport);
  const width = Math.min(AI_FLOATING_DEFAULT_SIZE.width, normalized.width);
  const height = Math.min(AI_FLOATING_DEFAULT_SIZE.height, normalized.height);
  return clampAiRect(
    {
      x: normalized.width - width - AI_FLOATING_DEFAULT_MARGIN,
      y: normalized.height - height - AI_FLOATING_DEFAULT_MARGIN,
      width,
      height,
    },
    normalized,
  );
}

function sameRect(left: WindowRect, right: WindowRect): boolean {
  return (
    left.x === right.x &&
    left.y === right.y &&
    left.width === right.width &&
    left.height === right.height
  );
}

function restoreRejectedSubmission(
  state: AiFloatingState,
  action: Extract<AiFloatingAction, { type: "ai.request_submit_failed" }>,
): AiFloatingState {
  if (
    state.activeRequestId !== action.requestId &&
    !state.pendingRequestIds.includes(action.requestId)
  )
    return !action.silent && state.messages.some(
      (message) => message.requestId === action.requestId,
    )
      ? setRequestError(state, action.requestId, action.code)
      : state;
  const mayChangeForeground = requestMayChangeForeground(
    state,
    action.requestId,
  );
  const userMessageId = `${action.requestId}:user`;
  const rejected = state.messages.find(
    (message) => message.id === userMessageId,
  );
  const restored = !action.preserveComposer && mayChangeForeground ? rejected?.attachments ?? [] : [];
  return {
    ...state,
    draft:
      !action.preserveComposer && mayChangeForeground && rejected !== undefined
        ? messageText(rejected)
        : state.draft,
    pendingAttachments: restored.length === 0 ? state.pendingAttachments : mergeAttachments(state.pendingAttachments, restored),
    restoredAttachmentIds: restored.length === 0 ? state.restoredAttachmentIds : [
      ...new Set([...state.restoredAttachmentIds, ...restored.map((attachment) => attachment.attachmentId)]),
    ],
    messages: (mayChangeForeground || action.silent
      ? state
      : setRequestError(state, action.requestId, action.code)
    ).messages.filter(
      (message) =>
        message.id !== userMessageId &&
        (!mayChangeForeground || message.requestId !== action.requestId),
    ),
    activeRequestId:
      state.activeRequestId === action.requestId ? null : state.activeRequestId,
    pendingRequestIds: state.pendingRequestIds.filter(
      (requestId) => requestId !== action.requestId,
    ),
    interactionResponseRequestId:
      state.interactionResponseRequestId === action.requestId
        ? null
        : state.interactionResponseRequestId,
    requestInteractions: state.requestInteractions.map((item) =>
      item.responseRequestId === action.requestId
        ? { ...item, responseRequestId: null }
        : item,
    ),
    statusText: mayChangeForeground || action.silent
      ? statusAfterSubmissionFailure(state, action.requestId)
      : state.statusText,
    errorCode: mayChangeForeground && !action.silent ? action.code : state.errorCode,
    errorRequestId: mayChangeForeground && !action.silent
      ? action.requestId
      : state.errorRequestId,
  };
}

function reduceConversationUpdate(
  state: AiFloatingState,
  update: BeichenConversationUpdate,
  createdAtUnixMs?: number,
  replay = false,
): AiFloatingState {
  const cotEnabled = (
    update as BeichenConversationUpdate & { cot_enabled?: boolean }
  ).cot_enabled;
  if (cotEnabled !== undefined) state = setCotVisibility(state, cotEnabled);
  const isTrackedRequest =
    state.activeRequestId === update.request_id ||
    state.pendingRequestIds.includes(update.request_id);
  if (!isTrackedRequest && !replay) {
    return state;
  }
  const key = conversationUpdateKey(update);
  if (
    update.sidecar_sequence !== null &&
    state.appliedConversationUpdates.some(
      (item) => item.requestId === update.request_id && item.key === key,
    )
  ) {
    return state;
  }
  return applyConversationUpdate(
    {
      ...state,
      appliedConversationUpdates: [
        ...state.appliedConversationUpdates,
        { requestId: update.request_id, key },
      ],
    },
    update,
    createdAtUnixMs,
  );
}

function conversationUpdateKey(update: BeichenConversationUpdate): string {
  if (update.sidecar_sequence !== null) {
    return `sequence:${update.sidecar_sequence}`;
  }
  const progress = update.progress;
  const reasoning = (
    progress as
      | (typeof progress & { reasoning?: AiConversationReasoning })
      | null
  )?.reasoning;
  return JSON.stringify([
    update.kind,
    update.text ?? null,
    update.code ?? null,
    update.completion_reason ?? null,
    progress === null
      ? null
      : [
          progress.item_id,
          progress.kind,
          progress.state,
          progress.label,
          progress.detail ?? null,
          progress.subagent_task ?? null,
          reasoning?.invocation_id ?? null,
        ],
    update.attachment ?? null,
    (update as BeichenConversationUpdate & { attachments?: unknown })
      .attachments ?? null,
    update.interaction ?? null,
  ]);
}

function applyConversationUpdate(
  state: AiFloatingState,
  update: BeichenConversationUpdate,
  createdAtUnixMs?: number,
): AiFloatingState {
  const wireUpdate = update as unknown as {
    kind: string;
    attachments?: unknown;
    attachment?: unknown;
  };
  const attachments = normalizeWireAttachments(
    wireUpdate.attachments ??
      (wireUpdate.attachment === undefined ? [] : [wireUpdate.attachment]),
  );
  const knownAttachmentIds = new Set(
    state.messages
      .filter((message) => message.role === "assistant")
      .flatMap((message) =>
        message.attachments.map((item) => item.attachmentId),
      ),
  );
  const pendingAutoPlayAudioAttachmentIds = [
    ...state.pendingAutoPlayAudioAttachmentIds,
    ...attachments
      .filter(
        (attachment) =>
          attachment.mediaKind === "audio" &&
          !knownAttachmentIds.has(attachment.attachmentId) &&
          !state.pendingAutoPlayAudioAttachmentIds.includes(
            attachment.attachmentId,
          ),
      )
      .map((attachment) => attachment.attachmentId),
  ];
  const progressed =
    update.progress === null ||
    (!state.cotEnabled && isReasoningProgressId(update.progress.item_id))
      ? state
      : upsertProgress(
          state,
          update.request_id,
          {
            id: update.progress.item_id,
            kind: update.progress.kind,
            state: update.progress.state,
            label: update.progress.label,
            detail: update.progress.detail,
            subagentTask: update.progress.subagent_task ?? null,
            ...(state.cotEnabled &&
            (
              update.progress as typeof update.progress & {
                reasoning?: AiConversationReasoning | null;
              }
            ).reasoning != null
              ? {
                  reasoning: (
                    update.progress as typeof update.progress & {
                      reasoning: AiConversationReasoning;
                    }
                  ).reasoning,
                }
              : {}),
          },
          createdAtUnixMs,
        );
  if (wireUpdate.kind === "attachment") {
    const withAttachment = appendAssistantAttachments(
      progressed,
      update.request_id,
      attachments,
      createdAtUnixMs,
    );
    return { ...withAttachment, pendingAutoPlayAudioAttachmentIds };
  }
  const withAttachmentsBase =
    attachments.length === 0
      ? progressed
      : appendAssistantAttachments(
          progressed,
          update.request_id,
          attachments,
          createdAtUnixMs,
        );
  const withAttachments = {
    ...withAttachmentsBase,
    pendingAutoPlayAudioAttachmentIds,
  };
  switch (update.kind) {
    case "started": {
      const resumed = state.requestInteractions.filter(
        (item) => item.responseRequestId === update.request_id,
      );
      return {
        ...withAttachments,
        activeRequestId: update.request_id,
        requestInteractions: state.requestInteractions.filter(
          (item) => item.responseRequestId !== update.request_id,
        ),
        resumedInteractionKeys: [
          ...state.resumedInteractionKeys,
          ...resumed.map((item) => interactionKey(item.interaction)),
        ],
        pendingInteraction: null,
        interactionResponseRequestId: null,
        statusText: "正在处理",
        errorCode: null,
        progressItems: [],
      };
    }
    case "status":
      return {
        ...withAttachments,
        statusText: !requestMayChangeForeground(state, update.request_id)
          ? state.statusText
          : update.progress === null
            ? (update.text ?? "正在处理")
            : null,
      };
    case "delta":
      return appendAssistantText(
        finishProgressKind(
          withAttachments,
          update.request_id,
          "thinking",
          "completed",
        ),
        update.request_id,
        update.text ?? "",
        createdAtUnixMs,
      );
    case "attachment":
      return withAttachments;
    case "interaction": {
      const interaction = normalizeWireInteraction(update.interaction);
      if (interaction === null) {
        return {
          ...setRequestError(
            withAttachments,
            update.request_id,
            "beichen.interaction_payload_invalid",
            createdAtUnixMs,
          ),
          activeRequestId:
            state.activeRequestId === update.request_id
              ? null
              : state.activeRequestId,
          pendingRequestIds: state.pendingRequestIds.filter(
            (requestId) => requestId !== update.request_id,
          ),
          statusText: requestMayChangeForeground(state, update.request_id)
            ? statusAfterTerminal(state, update.request_id)
            : state.statusText,
          errorCode: requestMayChangeForeground(state, update.request_id)
            ? "beichen.interaction_payload_invalid"
            : state.errorCode,
          errorRequestId: requestMayChangeForeground(state, update.request_id)
            ? update.request_id
            : state.errorRequestId,
        };
      }
      const questionState = appendAssistantQuestion(
        setRequestError(
          withAttachments,
          update.request_id,
          null,
          createdAtUnixMs,
        ),
        update.request_id,
        interaction,
        createdAtUnixMs,
      );
      return {
        ...questionState,
        activeRequestId:
          state.activeRequestId === update.request_id
            ? null
            : state.activeRequestId,
        pendingRequestIds: state.pendingRequestIds.filter(
          (requestId) => requestId !== update.request_id,
        ),
        requestInteractions: mergeRequestInteraction(
          state.requestInteractions,
          {
            requestId: update.request_id,
            interaction,
            responseRequestId: null,
          },
          state.resumedInteractionKeys,
        ),
        statusText: requestMayChangeForeground(state, update.request_id)
          ? interaction.kind === "confirmation"
            ? "等待确认"
            : "等待输入"
          : state.statusText,
        errorCode:
          requestMayChangeForeground(state, update.request_id) &&
          requestMayClearError(state, update.request_id)
            ? null
            : state.errorCode,
        errorRequestId:
          requestMayChangeForeground(state, update.request_id) &&
          requestMayClearError(state, update.request_id)
            ? null
            : state.errorRequestId,
        progressItems: finishActiveProgress(
          questionState,
          update.request_id,
          "completed",
        ),
        messages: finishMessageProgress(
          questionState.messages,
          update.request_id,
          "completed",
        ),
      };
    }
    case "completed": {
      const completed =
        update.completion_reason === "later_same_path_input"
          ? upsertProgress(
              withAttachments,
              update.request_id,
              {
                id: `${update.request_id}:handoff`,
                kind: "status",
                state: "completed",
                label: "已接续",
                detail: null,
              },
              createdAtUnixMs,
            )
          : withAttachments;
      return {
        ...completed,
        activeRequestId:
          state.activeRequestId === update.request_id
            ? null
            : state.activeRequestId,
        pendingRequestIds: state.pendingRequestIds.filter(
          (requestId) => requestId !== update.request_id,
        ),
        statusText: requestMayChangeForeground(state, update.request_id)
          ? statusAfterTerminal(state, update.request_id)
          : state.statusText,
        errorCode:
          requestMayChangeForeground(state, update.request_id) &&
          requestMayClearError(state, update.request_id)
            ? null
            : state.errorCode,
        errorRequestId:
          requestMayChangeForeground(state, update.request_id) &&
          requestMayClearError(state, update.request_id)
            ? null
            : state.errorRequestId,
        progressItems: finishActiveProgress(
          completed,
          update.request_id,
          "completed",
        ),
        messages: finishMessageProgress(
          completed.messages,
          update.request_id,
          "completed",
        ),
      };
    }
    case "failed": {
      const failed = setRequestError(
        withAttachments,
        update.request_id,
        update.code ?? "beichen.request_failed",
        createdAtUnixMs,
      );
      return {
        ...failed,
        requestInteractions: releaseInteractionResponse(
          state.requestInteractions,
          update.request_id,
        ),
        activeRequestId:
          state.activeRequestId === update.request_id
            ? null
            : state.activeRequestId,
        pendingRequestIds: state.pendingRequestIds.filter(
          (requestId) => requestId !== update.request_id,
        ),
        statusText: requestMayChangeForeground(state, update.request_id)
          ? statusAfterTerminal(state, update.request_id)
          : state.statusText,
        errorCode: requestMayChangeForeground(state, update.request_id)
          ? (update.code ?? "beichen.request_failed")
          : state.errorCode,
        errorRequestId: requestMayChangeForeground(state, update.request_id)
          ? update.request_id
          : state.errorRequestId,
        progressItems: finishActiveProgress(
          withAttachments,
          update.request_id,
          "failed",
        ),
        messages: finishMessageProgress(
          failed.messages,
          update.request_id,
          "failed",
        ),
      };
    }
    case "cancelled":
      return {
        ...withAttachments,
        requestInteractions: releaseInteractionResponse(
          state.requestInteractions,
          update.request_id,
        ),
        pendingAutoPlayAudioAttachmentIds:
          withAttachments.pendingAutoPlayAudioAttachmentIds.filter(
            (id) =>
              !withAttachments.messages.some(
                (message) =>
                  message.requestId === update.request_id &&
                  message.attachments.some(
                    (attachment) => attachment.attachmentId === id,
                  ),
              ),
          ),
        activeRequestId:
          state.activeRequestId === update.request_id
            ? null
            : state.activeRequestId,
        pendingRequestIds: state.pendingRequestIds.filter(
          (requestId) => requestId !== update.request_id,
        ),
        statusText: requestMayChangeForeground(state, update.request_id)
          ? (statusAfterTerminal(state, update.request_id) ?? "已停止")
          : state.statusText,
        errorCode:
          requestMayChangeForeground(state, update.request_id) &&
          requestMayClearError(state, update.request_id)
            ? null
            : state.errorCode,
        errorRequestId:
          requestMayChangeForeground(state, update.request_id) &&
          requestMayClearError(state, update.request_id)
            ? null
            : state.errorRequestId,
        progressItems: finishActiveProgress(
          withAttachments,
          update.request_id,
          "cancelled",
        ),
        messages: finishMessageProgress(
          withAttachments.messages,
          update.request_id,
          "cancelled",
        ),
      };
  }
}

function statusAfterTerminal(
  state: AiFloatingState,
  requestId: string,
): string | null {
  const queuedCount = state.pendingRequestIds.filter(
    (pendingRequestId) =>
      pendingRequestId !== requestId &&
      pendingRequestId !== state.activeRequestId,
  ).length;
  if (state.activeRequestId !== null && state.activeRequestId !== requestId) {
    return queuedCount === 0
      ? "正在处理"
      : `正在处理，另有 ${queuedCount} 条消息排队`;
  }
  return queuedCount === 0 ? null : `另有 ${queuedCount} 条消息排队`;
}

function requestMayChangeForeground(
  state: AiFloatingState,
  requestId: string,
): boolean {
  const foreground = state.activeRequestId ?? state.lastRequestId;
  return foreground === null || foreground === requestId;
}

function requestMayClearError(
  state: AiFloatingState,
  requestId: string,
): boolean {
  return state.errorCode === null || state.errorRequestId === requestId;
}

function interactionKey(interaction: AiConversationInteraction): string {
  return `${interaction.runId.length}:${interaction.runId}${interaction.interactionId}`;
}

function releaseInteractionResponse(
  items: ReadonlyArray<AiRequestInteraction>,
  requestId: string,
): ReadonlyArray<AiRequestInteraction> {
  return items.map((item) =>
    item.responseRequestId === requestId
      ? { ...item, responseRequestId: null }
      : item,
  );
}

function mergeRequestInteraction(
  current: ReadonlyArray<AiRequestInteraction>,
  incoming: AiRequestInteraction,
  resumedKeys: ReadonlyArray<string>,
): ReadonlyArray<AiRequestInteraction> {
  const key = interactionKey(incoming.interaction);
  if (resumedKeys.includes(key)) return current;
  const existing = current.findIndex(
    (item) => interactionKey(item.interaction) === key,
  );
  if (existing < 0) return [...current, incoming];
  return current.map((item, index) =>
    index === existing
      ? {
          ...incoming,
          responseRequestId: item.responseRequestId,
          ...(item.expired ? { expired: true } : {}),
        }
      : item,
  );
}

function projectRequestInteractions(state: AiFloatingState): AiFloatingState {
  if (state.requestInteractions.length === 0) return state;
  // A waiting older request never turns the current request's composer into an approval form.
  const waiting =
    state.activeRequestId === null
      ? state.requestInteractions.find((item) => !item.expired)
      : undefined;
  const pendingInteraction = waiting?.interaction ?? null;
  const interactionResponseRequestId = waiting?.responseRequestId ?? null;
  if (
    state.pendingInteraction === pendingInteraction &&
    state.interactionResponseRequestId === interactionResponseRequestId
  )
    return state;
  return { ...state, pendingInteraction, interactionResponseRequestId };
}

function setRequestError(
  state: AiFloatingState,
  requestId: string,
  code: string | null,
  createdAtUnixMs?: number,
): AiFloatingState {
  const cleared = {
    ...state,
    messages: state.messages.map((message) =>
      message.requestId === requestId &&
      message.role === "assistant" &&
      message.errorCode != null
        ? { ...message, errorCode: null }
        : message,
    ),
  };
  return appendAssistantFragment(
    cleared,
    requestId,
    (message) => ({ ...message, errorCode: code }),
    createdAtUnixMs,
  );
}

function normalizeWireInteraction(
  value: unknown,
): AiConversationInteraction | null {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    return null;
  }
  const interaction = value as Record<string, unknown>;
  const { options } = interaction;
  if (
    typeof interaction.run_id !== "string" ||
    interaction.run_id.length === 0 ||
    typeof interaction.interaction_id !== "string" ||
    interaction.interaction_id.length === 0 ||
    (interaction.kind !== "input" && interaction.kind !== "confirmation") ||
    typeof interaction.prompt !== "string" ||
    interaction.prompt.length === 0 ||
    (interaction.subject !== undefined &&
      typeof interaction.subject !== "string") ||
    (options !== undefined &&
      (!Array.isArray(options) ||
        (interaction.kind !== "input" && options.length !== 0) ||
        options.length > 3 ||
        options.some((option) => typeof option !== "string" || !option.trim() || Array.from(option).length > 240))) ||
    typeof interaction.metadata !== "object" ||
    interaction.metadata === null ||
    Array.isArray(interaction.metadata) ||
    (interaction.expected_format !== undefined &&
      interaction.expected_format !== null &&
      (typeof interaction.expected_format !== "object" ||
        Array.isArray(interaction.expected_format))) ||
    (interaction.expires_at_unix_ms !== undefined &&
      interaction.expires_at_unix_ms !== null &&
      (typeof interaction.expires_at_unix_ms !== "number" ||
        !Number.isSafeInteger(interaction.expires_at_unix_ms) ||
        interaction.expires_at_unix_ms <= 0))
  ) {
    return null;
  }
  return {
    runId: interaction.run_id,
    interactionId: interaction.interaction_id,
    kind: interaction.kind,
    prompt: interaction.prompt,
    subject:
      typeof interaction.subject === "string" ? interaction.subject : null,
    ...(Array.isArray(options) ? { options } : {}),
    expectedFormat:
      interaction.expected_format === undefined ||
      interaction.expected_format === null
        ? null
        : (interaction.expected_format as Record<string, unknown>),
    expiresAtUnixMs:
      typeof interaction.expires_at_unix_ms === "number"
        ? interaction.expires_at_unix_ms
        : null,
    metadata: interaction.metadata as Record<string, unknown>,
  };
}

function statusAfterSubmissionFailure(
  state: AiFloatingState,
  requestId: string,
): string | null {
  const queuedCount = state.pendingRequestIds.filter(
    (pendingRequestId) =>
      pendingRequestId !== requestId &&
      pendingRequestId !== state.activeRequestId,
  ).length;
  if (state.activeRequestId !== null && state.activeRequestId !== requestId) {
    return queuedCount === 0
      ? "正在处理"
      : `正在处理，另有 ${queuedCount} 条消息排队`;
  }
  return queuedCount === 0 ? null : `另有 ${queuedCount} 条消息排队`;
}

function appendAssistantText(
  state: AiFloatingState,
  requestId: string,
  text: string,
  createdAtUnixMs?: number,
): AiFloatingState {
  if (text.length === 0) return state;
  const statusText = !requestMayChangeForeground(state, requestId)
    ? state.statusText
    : null;
  return {
    ...appendAssistantFragment(
      state,
      requestId,
      (message) => {
        const { nativePublicBody: _previouslyConfirmed, ...source } = message;
        return { ...source, blocks: appendTextBlock(source.blocks, text) };
      },
      createdAtUnixMs,
    ),
    statusText,
  };
}

export function assistantQuestionVisible(
  messages: ReadonlyArray<AiConversationMessage>,
  requestId: string,
  interaction: AiConversationInteraction,
): boolean {
  return containsInteractionQuestion(
    messages.filter(message => message.role === "assistant" && message.requestId === requestId).map(messageText).join(""),
    interaction,
  );
}

function appendAssistantQuestion(
  state: AiFloatingState,
  requestId: string,
  interaction: AiConversationInteraction,
  createdAtUnixMs?: number,
): AiFloatingState {
  if (assistantQuestionVisible(state.messages, requestId, interaction)) return state;
  const hasText = state.messages.some(message => message.requestId === requestId && message.role === "assistant" && messageText(message).length > 0);
  return appendAssistantText(state, requestId, `${hasText ? "\n\n" : ""}${interactionQuestionText(interaction)}`, createdAtUnixMs);
}

function appendAssistantAttachments(
  state: AiFloatingState,
  requestId: string,
  attachments: ReadonlyArray<AiConversationAttachment>,
  createdAtUnixMs?: number,
): AiFloatingState {
  if (attachments.length === 0) return state;
  const knownIds = new Set(
    state.messages
      .filter(
        (message) =>
          message.requestId === requestId && message.role === "assistant",
      )
      .flatMap((message) =>
        message.attachments.map((attachment) => attachment.attachmentId),
      ),
  );
  const incoming = attachments.filter(
    (attachment) => !knownIds.has(attachment.attachmentId),
  );
  if (incoming.length === 0) return state;
  const statusText = !requestMayChangeForeground(state, requestId)
    ? state.statusText
    : null;
  return {
    ...appendAssistantFragment(
      state,
      requestId,
      (message) => ({
        ...message,
        attachments: mergeAttachments(message.attachments, incoming),
        blocks: [
          ...message.blocks,
          ...incoming.map((attachment): AiConversationBlock => ({
            kind: "attachment",
            attachment,
          })),
        ],
      }),
      createdAtUnixMs,
      true,
    ),
    statusText,
  };
}

function appendAssistantFragment(
  state: AiFloatingState,
  requestId: string,
  updateMessage: (message: AiConversationMessage) => AiConversationMessage,
  createdAtUnixMs?: number,
  allowAttachedFragment = false,
): AiFloatingState {
  const last = state.messages.at(-1);
  if (
    last?.role === "assistant" &&
    last.requestId === requestId &&
    (allowAttachedFragment || last.attachments.every((attachment) =>
      last.blocks.some((block) =>
        block.kind === "attachment" &&
        block.attachment.attachmentId === attachment.attachmentId,
      ),
    )) &&
    last.errorCode == null
  ) {
    return {
      ...state,
      messages: [...state.messages.slice(0, -1), updateMessage(last)],
    };
  }
  const firstId = `${requestId}:assistant`;
  let id = firstId;
  let fragment = 1;
  while (state.messages.some((message) => message.id === id)) {
    id = `${firstId}:${fragment}`;
    fragment += 1;
  }
  return {
    ...state,
    messages: [
      ...state.messages,
      updateMessage({
        id,
        requestId,
        role: "assistant",
        blocks: [],
        attachments: [],
        ...(createdAtUnixMs === undefined ? {} : { createdAtUnixMs }),
      }),
    ],
  };
}

// This projection belongs to the painter only. The transcript, interaction
// state, copy actions, and terminal reconciliation never consume these rows.
export function projectNativeVisibleText(state: AiFloatingState, snapshot: NativeVisibleText | null): Readonly<{
  messages: ReadonlyArray<AiConversationMessage>;
  messageId: string;
  textOrdinal: number;
}> | null {
  if (snapshot === null || snapshot.text.trim() === "") return null;
  const requestId = snapshot.request_id;
  // Native response delivery prefixes a later public response with a blank
  // line. Apply the same framing to its provisional body for reconciliation.
  const preview = snapshot.prior_text_utf16 === 0 ? snapshot.text : `\n\n${snapshot.text}`;
  const replies = state.messages.filter((message) => message.role === "assistant" && message.requestId === requestId);
  const body = replies.map(messageText).join("");
  const last = replies.at(-1);
  if (last?.errorCode != null || state.requestInteractions.some((item) => item.requestId === requestId)) return null;

  if (body.length === snapshot.prior_text_utf16 && state.activeRequestId === requestId &&
      state.pendingRequestIds.includes(requestId)) {
    const projected = appendAssistantFragment(state, requestId, (message) => ({
      ...message,
      blocks: appendTextBlock(message.blocks, preview),
    }));
    const row = projected.messages.at(-1)!;
    return { messages: projected.messages, messageId: row.id, textOrdinal: textBlockCount(row) - 1 };
  }

  // Canonical bytes already replaced the draft; do not draw them twice. If
  // the prefix agrees, preserve the same read-only widget until the inbox
  // receipt enables final controls, without adding even one unconfirmed byte.
  if (last === undefined || last.nativePublicBody === true ||
      !body.slice(snapshot.prior_text_utf16).startsWith(preview) ||
      !last.blocks.filter((block) => block.kind === "text").at(-1)?.text.includes(preview)) return null;
  return { messages: state.messages, messageId: last.id, textOrdinal: textBlockCount(last) - 1 };
}

function textBlockCount(message: AiConversationMessage): number {
  return message.blocks.filter((block) => block.kind === "text").length;
}

function mergeAttachments(
  current: ReadonlyArray<AiConversationAttachment>,
  incoming: ReadonlyArray<AiConversationAttachment>,
): ReadonlyArray<AiConversationAttachment> {
  const result = [...current];
  for (const attachment of incoming) {
    if (
      !result.some(
        (existing) => existing.attachmentId === attachment.attachmentId,
      )
    ) {
      result.push(attachment);
    }
  }
  return result;
}

function upsertProgress(
  state: AiFloatingState,
  requestId: string,
  progress: AiConversationProgress,
  createdAtUnixMs?: number,
): AiFloatingState {
  const existing = state.progressItems.findIndex(
    (item) => item.id === progress.id,
  );
  const progressItems =
    existing < 0
      ? [...state.progressItems, progress]
      : state.progressItems.map((item, index) =>
          index === existing ? progress : item,
        );
  const messageIndex = state.messages.findIndex(
    (message) =>
      message.requestId === requestId &&
      message.role === "assistant" &&
      message.blocks.some((block) =>
        block.kind === "progress"
          ? block.progress.id === progress.id
          : block.kind === "subagent" && block.subagent.id === progress.id,
      ),
  );
  const reasoning = progress.reasoning;
  if (
    messageIndex < 0 &&
    reasoning?.scope === "tool_round" &&
    state.messages.some(
      (message) =>
        message.requestId === requestId &&
        message.role === "assistant" &&
        message.blocks.some((block) => {
          const id =
            block.kind === "progress" &&
            (block.progress.kind === "tool_call" ||
              block.progress.kind === "tool_result")
              ? block.progress.id
              : block.kind === "subagent"
                ? block.subagent.id
                : null;
          return id !== null && reasoning.tool_call_ids.includes(id);
        }),
    )
  ) {
    // Debug-view catch-up belongs beside its original tool, not after an insertion.
    return {
      ...state,
      messages: mergeHistoryReasoning(state.messages, [
        {
          id: `${requestId}:assistant`,
          requestId,
          role: "assistant",
          blocks: [{ kind: "progress", progress }],
          attachments: [],
        },
      ]),
      progressItems: requestMayChangeForeground(state, requestId)
        ? progressItems
        : state.progressItems,
    };
  }
  const updateMessage = (message: AiConversationMessage) =>
    isWorkbenchSubmitCall(progress)
      ? upsertSubagentBlock(message, progress)
      : isWorkbenchSubmitResult(progress, message.blocks)
        ? updateSubagentResult(message, progress)
        : upsertProgressBlock(message, progress);
  return {
    ...(messageIndex < 0
      ? appendAssistantFragment(
          state,
          requestId,
          updateMessage,
          createdAtUnixMs,
        )
      : {
          ...state,
          messages: state.messages.map((message, index) =>
            index === messageIndex ? updateMessage(message) : message,
          ),
        }),
    progressItems: requestMayChangeForeground(state, requestId)
      ? progressItems
      : state.progressItems,
  };
}

function finishProgressKind(
  state: AiFloatingState,
  requestId: string,
  kind: AiConversationProgress["kind"],
  result: AiConversationProgress["state"],
): AiFloatingState {
  return {
    ...state,
    progressItems: requestMayChangeForeground(state, requestId)
      ? state.progressItems.map((item) =>
          item.kind === kind && item.state === "running"
            ? { ...item, state: result }
            : item,
        )
      : state.progressItems,
    messages: state.messages.map((message) =>
      message.requestId !== requestId
        ? message
        : {
            ...message,
            blocks: message.blocks.map((block) =>
              block.kind === "progress" &&
              block.progress.kind === kind &&
              block.progress.state === "running"
                ? { ...block, progress: { ...block.progress, state: result } }
                : block,
            ),
          },
    ),
  };
}

function finishActiveProgress(
  state: AiFloatingState,
  requestId: string,
  result: FinishedProgressState,
): ReadonlyArray<AiConversationProgress> {
  return requestMayChangeForeground(state, requestId)
    ? finishRunningProgress(state.progressItems, result)
    : state.progressItems;
}

function finishRunningProgress(
  items: ReadonlyArray<AiConversationProgress>,
  result: FinishedProgressState,
): ReadonlyArray<AiConversationProgress> {
  return items.map((item) => finishProgressItem(item, result));
}

type FinishedProgressState = Exclude<AiConversationProgress["state"], "running"> | "cancelled";

function finishProgressItem(item: AiConversationProgress, result: FinishedProgressState): AiConversationProgress {
  if (item.state !== "running") return item;
  // Cancellation is a request outcome, not a new wire progress state.
  return result === "cancelled" ? { ...item, state: "completed", cancelled: true } : { ...item, state: result };
}

function finishMessageProgress(
  messages: ReadonlyArray<AiConversationMessage>,
  requestId: string,
  result: FinishedProgressState,
): ReadonlyArray<AiConversationMessage> {
  return messages.map((message) =>
    message.requestId === requestId && message.role === "assistant"
      ? {
          ...message,
          blocks: message.blocks.map((block) => {
            if (block.kind === "progress") {
              const progress = finishProgressItem(block.progress, result);
              return progress === block.progress ? block : { ...block, progress };
            }
            return block;
          }),
        }
      : message,
  );
}

const SUBAGENT_TOOL_NAMES = new Set([
  "yichen.workbench.run_submit",
  "yichen.workbench.task_submit",
]);

export function messageText(message: AiConversationMessage): string {
  return message.blocks
    .filter(
      (block): block is Extract<AiConversationBlock, { kind: "text" }> =>
        block.kind === "text",
    )
    .map((block) => block.text)
    .join("");
}

export function messageProgressCount(message: AiConversationMessage): number {
  return message.blocks.filter(
    (block) => block.kind === "progress" || block.kind === "subagent",
  ).length;
}

function appendTextBlock(
  blocks: ReadonlyArray<AiConversationBlock>,
  text: string,
): ReadonlyArray<AiConversationBlock> {
  const last = blocks[blocks.length - 1];
  if (last !== undefined && last.kind === "text") {
    return [
      ...blocks.slice(0, -1),
      { kind: "text", text: `${last.text}${text}` },
    ];
  }
  return [...blocks, { kind: "text", text }];
}

function isWorkbenchSubmitCall(item: AiConversationProgress): boolean {
  return (
    item.kind === "tool_call" &&
    item.detail !== null &&
    (SUBAGENT_TOOL_NAMES.has(item.detail) ||
      (item.detail === "yichen_invoke_tool" &&
        typeof item.subagentTask === "string" &&
        item.subagentTask.trim().length > 0))
  );
}

function isWorkbenchSubmitResult(
  item: AiConversationProgress,
  blocks: ReadonlyArray<AiConversationBlock>,
): boolean {
  return (
    item.kind === "tool_result" &&
    item.detail !== null &&
    (SUBAGENT_TOOL_NAMES.has(item.detail) ||
      (item.detail === "yichen_invoke_tool" &&
        ((typeof item.subagentTask === "string" &&
          item.subagentTask.trim().length > 0) ||
          blocks.some(
            (block) =>
              block.kind === "subagent" &&
              block.subagent.id === item.id &&
              block.subagent.toolName === item.detail,
          ))))
  );
}

function upsertSubagentBlock(
  message: AiConversationMessage,
  item: AiConversationProgress,
): AiConversationMessage {
  const existing = message.blocks.findIndex(
    (block) => block.kind === "subagent" && block.subagent.id === item.id,
  );
  const subagent: AiConversationSubagent = {
    id: item.id,
    toolName: item.detail ?? item.label,
    task: item.subagentTask ?? null,
    state: "running",
  };
  if (existing < 0) {
    return {
      ...message,
      blocks: [...message.blocks, { kind: "subagent", subagent }],
    };
  }
  return {
    ...message,
    blocks: message.blocks.map((block, index) =>
      index === existing ? { kind: "subagent", subagent } : block,
    ),
  };
}

function updateSubagentResult(
  message: AiConversationMessage,
  item: AiConversationProgress,
): AiConversationMessage {
  const state = item.state === "completed" ? "completed" : "failed";
  if (
    !message.blocks.some(
      (block) => block.kind === "subagent" && block.subagent.id === item.id,
    )
  ) {
    return {
      ...message,
      blocks: [
        ...message.blocks,
        {
          kind: "subagent",
          subagent: {
            id: item.id,
            toolName: item.detail ?? item.label,
            task: item.subagentTask ?? null,
            state,
          },
        },
      ],
    };
  }
  return {
    ...message,
    blocks: message.blocks.map((block) =>
      block.kind === "subagent" && block.subagent.id === item.id
        ? { ...block, subagent: { ...block.subagent, state } }
        : block,
    ),
  };
}

function upsertProgressBlock(
  message: AiConversationMessage,
  item: AiConversationProgress,
): AiConversationMessage {
  const existing = message.blocks.findIndex(
    (block) => block.kind === "progress" && block.progress.id === item.id,
  );
  if (existing < 0) {
    return {
      ...message,
      blocks: [...message.blocks, { kind: "progress", progress: item }],
    };
  }
  return {
    ...message,
    blocks: message.blocks.map((block, index) =>
      index === existing ? { kind: "progress", progress: item } : block,
    ),
  };
}

export function isWholeNativeHistoryBody(
  role: AiConversationMessage["role"],
  text: string,
  orderedBlockCount: number,
  blocks: ReadonlyArray<AiConversationBlock>,
  progress: ReadonlyArray<AiConversationProgress>,
): boolean {
  // Native pages contain whole rows. Do not use the legacy text-only fallback
  // or a projection which had to omit malformed or missing ordered blocks.
  const failedThinking = (item: AiConversationProgress) => item.kind === "thinking" && item.state === "failed";
  return role === "assistant" && orderedBlockCount > 0 && orderedBlockCount === blocks.length && text !== "" &&
    !progress.some(failedThinking) && !blocks.some((block) => block.kind === "progress" && failedThinking(block.progress)) &&
    blocks.map((block) => block.kind === "text" ? block.text : "").join("") === text;
}

export function normalizeConversationBlocks(
  blocks: ReadonlyArray<AiConversationBlock>,
  canonicalProgress: ReadonlyArray<AiConversationProgress> = [],
): ReadonlyArray<AiConversationBlock> {
  const progressById = new Map(
    canonicalProgress.map((item) => [item.id, item]),
  );
  const normalized: AiConversationBlock[] = [];
  for (const sourceBlock of blocks) {
    const canonical =
      sourceBlock.kind === "progress"
        ? progressById.get(sourceBlock.progress.id)
        : undefined;
    const block =
      canonical === undefined
        ? sourceBlock
        : {
            kind: "progress" as const,
            progress:
              sourceBlock.kind === "progress" &&
              sourceBlock.progress.subagentTask != null &&
              canonical.subagentTask == null
                ? {
                    ...canonical,
                    subagentTask: sourceBlock.progress.subagentTask,
                  }
                : canonical,
          };
    if (block.kind !== "progress") {
      normalized.push(block);
      continue;
    }
    const item = block.progress;
    if (
      sourceBlock.kind === "progress" &&
      isWorkbenchSubmitCall(sourceBlock.progress) &&
      item.kind === "tool_result"
    ) {
      normalized.push({
        kind: "subagent",
        subagent: {
          id: item.id,
          toolName: sourceBlock.progress.detail ?? sourceBlock.progress.label,
          task: sourceBlock.progress.subagentTask ?? null,
          state: item.state === "completed" ? "completed" : "failed",
        },
      });
      continue;
    }
    if (isWorkbenchSubmitCall(item)) {
      normalized.push({
        kind: "subagent",
        subagent: {
          id: item.id,
          toolName: item.detail ?? item.label,
          task: item.subagentTask ?? null,
          state: "running",
        },
      });
    } else if (isWorkbenchSubmitResult(item, normalized)) {
      const existingIndex = normalized.findIndex(
        (candidate) =>
          candidate.kind === "subagent" && candidate.subagent.id === item.id,
      );
      if (existingIndex >= 0) {
        const existing = normalized[existingIndex];
        if (existing !== undefined && existing.kind === "subagent") {
          normalized[existingIndex] = {
            kind: "subagent",
            subagent: {
              ...existing.subagent,
              state: item.state === "completed" ? "completed" : "failed",
            },
          };
        }
      } else {
        normalized.push({
          kind: "subagent",
          subagent: {
            id: item.id,
            toolName: item.detail ?? item.label,
            task: item.subagentTask ?? null,
            state: item.state === "completed" ? "completed" : "failed",
          },
        });
      }
    } else {
      normalized.push(block);
    }
  }
  return normalized;
}

function mergeConversationSummaries(
  current: ReadonlyArray<AiConversationSummary>,
  incoming: ReadonlyArray<AiConversationSummary>,
): ReadonlyArray<AiConversationSummary> {
  const byId = new Map(current.map((item) => [item.sessionId, item]));
  for (const item of incoming) byId.set(item.sessionId, item);
  return [...byId.values()].sort(
    (left, right) => right.updatedAtUnixMs - left.updatedAtUnixMs,
  );
}

function mergeConversationMessages(
  older: ReadonlyArray<AiConversationMessage>,
  newer: ReadonlyArray<AiConversationMessage>,
): ReadonlyArray<AiConversationMessage> {
  const newerIds = new Set(newer.map((message) => message.id));
  return [...older.filter((message) => !newerIds.has(message.id)), ...newer];
}

function isReasoningProgressId(id: string): boolean {
  return id.startsWith("reasoning:");
}

function withoutProgressReasoning(
  progress: AiConversationProgress,
): AiConversationProgress {
  if (progress.reasoning == null) return progress;
  const { reasoning: _reasoning, ...normal } = progress;
  return normal;
}

function withoutMessageReasoning(
  messages: ReadonlyArray<AiConversationMessage>,
  interactionRequestIds: ReadonlyArray<string> = [],
): ReadonlyArray<AiConversationMessage> {
  let changed = false;
  const result = messages.flatMap((message): AiConversationMessage[] => {
    let blocksChanged = false;
    const blocks = message.blocks.flatMap((block): AiConversationBlock[] => {
      if (block.kind !== "progress") return [block];
      if (isReasoningProgressId(block.progress.id)) {
        blocksChanged = true;
        return [];
      }
      const progress = withoutProgressReasoning(block.progress);
      if (progress === block.progress) return [block];
      blocksChanged = true;
      return [{ kind: "progress" as const, progress }];
    });
    if (!blocksChanged) return [message];
    changed = true;
    if (
      blocks.length === 0 &&
      message.attachments.length === 0 &&
      message.errorCode == null &&
      !interactionRequestIds.includes(message.requestId)
    )
      return [];
    return [{ ...message, blocks }];
  });
  return changed ? result : messages;
}

function setCotVisibility(
  state: AiFloatingState,
  enabled: boolean,
): AiFloatingState {
  if (enabled) return state.cotEnabled ? state : { ...state, cotEnabled: true };
  const messages = withoutMessageReasoning(
    state.messages,
    state.requestInteractions.map((item) => item.requestId),
  );
  const progressItems = state.progressItems
    .filter((item) => !isReasoningProgressId(item.id))
    .map(withoutProgressReasoning);
  if (
    !state.cotEnabled &&
    messages === state.messages &&
    progressItems.length === state.progressItems.length &&
    progressItems.every((item, index) => item === state.progressItems[index])
  )
    return state;
  return {
    ...state,
    cotEnabled: false,
    cotTruncated: false,
    messages,
    progressItems,
  };
}

function mergeHistoryReasoning(
  current: ReadonlyArray<AiConversationMessage>,
  incoming: ReadonlyArray<AiConversationMessage>,
): ReadonlyArray<AiConversationMessage> {
  let result = current;
  for (const source of incoming) {
    if (source.role !== "assistant") continue;
    for (
      let sourceIndex = 0;
      sourceIndex < source.blocks.length;
      sourceIndex += 1
    ) {
      const block = source.blocks[sourceIndex];
      if (block?.kind !== "progress" || block.progress.reasoning == null)
        continue;
      const reasoning = block.progress.reasoning;
      const sameRequest = (message: AiConversationMessage) =>
        message.requestId === source.requestId && message.role === "assistant";
      let messageIndex = result.findIndex(
        (message) =>
          sameRequest(message) &&
          message.blocks.some(
            (candidate) =>
              candidate.kind === "progress" &&
              candidate.progress.id === block.progress.id,
          ),
      );
      let blockIndex = -1;
      if (messageIndex >= 0) {
        const message = result[messageIndex];
        if (message === undefined) continue;
        const existingBlock = message.blocks.find(
          (candidate) =>
            candidate.kind === "progress" &&
            candidate.progress.id === block.progress.id,
        );
        if (JSON.stringify(existingBlock) === JSON.stringify(block)) continue;
        const blocks = message.blocks.map((candidate) =>
          candidate.kind === "progress" &&
          candidate.progress.id === block.progress.id
            ? block
            : candidate,
        );
        result = result.map((candidate, index) =>
          index === messageIndex ? { ...message, blocks } : candidate,
        );
        continue;
      }
      const nextAnchor = source.blocks
        .slice(sourceIndex + 1)
        .find(
          (candidate) =>
            candidate.kind !== "progress" ||
            candidate.progress.reasoning == null,
        );
      for (let index = 0; index < result.length; index += 1) {
        const message = result[index];
        if (message === undefined || !sameRequest(message)) continue;
        const anchor = message.blocks.findIndex((candidate) => {
          if (reasoning.scope === "tool_round") {
            const id =
              candidate.kind === "progress"
                ? candidate.progress.id
                : candidate.kind === "subagent"
                  ? candidate.subagent.id
                  : null;
            return id !== null && reasoning.tool_call_ids.includes(id);
          }
          return nextAnchor?.kind === "text" && candidate.kind === "text"
            ? nextAnchor.text.length > 0 &&
                candidate.text.includes(nextAnchor.text)
            : nextAnchor?.kind === "progress" && candidate.kind === "progress"
              ? nextAnchor.progress.id === candidate.progress.id
              : false;
        });
        if (anchor >= 0) {
          messageIndex = index;
          blockIndex = anchor;
          break;
        }
      }
      if (messageIndex < 0) {
        for (let index = 0; index < result.length; index += 1) {
          const message = result[index];
          if (message === undefined || !sameRequest(message)) continue;
          messageIndex = index;
          if (
            message.createdAtUnixMs !== undefined &&
            message.createdAtUnixMs >= reasoning.observed_at_unix_ms
          )
            break;
        }
        const message = result[messageIndex];
        blockIndex =
          message?.blocks.findIndex((candidate) => candidate.kind === "text") ??
          -1;
      }
      if (messageIndex < 0) {
        result = [...result, { ...source, blocks: [block], attachments: [] }];
      } else {
        const message = result[messageIndex];
        if (message === undefined) continue;
        const at = blockIndex < 0 ? message.blocks.length : blockIndex;
        const blocks = [
          ...message.blocks.slice(0, at),
          block,
          ...message.blocks.slice(at),
        ];
        result = result.map((candidate, index) =>
          index === messageIndex ? { ...message, blocks } : candidate,
        );
      }
    }
  }
  return result;
}

function mergeSyncedHistoryMessages(
  current: ReadonlyArray<AiConversationMessage>,
  incoming: ReadonlyArray<AiConversationMessage>,
  pendingRequestIds: ReadonlyArray<string>,
): ReadonlyArray<AiConversationMessage> {
  const byId = new Map(current.map((message) => [message.id, message]));
  let changed = false;
  for (const message of incoming) {
    const existing = byId.get(message.id);
    if (
      existing !== undefined &&
      existing.createdAtUnixMs === undefined &&
      message.createdAtUnixMs !== undefined
    ) {
      // Backfill metadata without changing the already displayed chronology.
      byId.set(message.id, {
        ...existing,
        createdAtUnixMs: message.createdAtUnixMs,
      });
      changed = true;
    }
  }
  let result = current.map((message) => byId.get(message.id) ?? message);
  for (const message of incoming) {
    if (
      byId.has(message.id) ||
      pendingRequestIds.includes(message.requestId) ||
      result.some(
        (item) =>
          item.requestId === message.requestId && item.role === message.role,
      )
    )
      continue;
    let insertAt = -1;
    if (message.createdAtUnixMs !== undefined) {
      insertAt = result.findIndex(
        (item) =>
          item.createdAtUnixMs !== undefined &&
          (item.createdAtUnixMs > message.createdAtUnixMs! ||
            (item.createdAtUnixMs === message.createdAtUnixMs &&
              item.role === "assistant" &&
              message.role === "user")),
      );
    }
    if (insertAt < 0) {
      const sourceIndex = incoming.indexOf(message);
      const next = incoming
        .slice(sourceIndex + 1)
        .find((item) => byId.has(item.id));
      if (next !== undefined)
        insertAt = result.findIndex((item) => item.id === next.id);
    }
    if (insertAt < 0) insertAt = result.length;
    result = [...result.slice(0, insertAt), message, ...result.slice(insertAt)];
    byId.set(message.id, message);
    changed = true;
  }
  return changed ? result : current;
}

function normalizeWireAttachments(value: unknown): AiConversationAttachment[] {
  if (!Array.isArray(value)) return [];
  return value.flatMap((item) => {
    if (item === null || typeof item !== "object") return [];
    const record = item as Record<string, unknown>;
    const attachmentId = stringField(record, "attachment_id", "attachmentId");
    const displayName = stringField(record, "display_name", "displayName");
    const transferId = stringField(record, "transfer_id", "transferId");
    const rawKind = stringField(record, "media_kind", "mediaKind");
    if (attachmentId === null || displayName === null) return [];
    if (record.metadata != null && !isConversationAttachmentMetadata(record.metadata)) return [];
    return [
      {
        attachmentId,
        transferId: transferId ?? attachmentId,
        displayName,
        mediaKind: isMediaKind(rawKind) ? rawKind : "file",
        mimeType: stringField(record, "mime_type", "mimeType"),
        sizeBytes: numberField(record, "size_bytes", "sizeBytes") ?? 0,
        temporary: booleanField(record, "temporary") ?? true,
        capabilities: attachmentCapabilities(record.capabilities),
        ...(record.metadata == null ? {} : { metadata: record.metadata as ConversationAttachmentMetadataV1 }),
      },
    ];
  });
}

function stringField(
  record: Record<string, unknown>,
  ...keys: string[]
): string | null {
  for (const key of keys) {
    if (typeof record[key] === "string" && record[key].length > 0) {
      return record[key] as string;
    }
  }
  return null;
}

function numberField(
  record: Record<string, unknown>,
  ...keys: string[]
): number | null {
  for (const key of keys) {
    if (typeof record[key] === "number" && Number.isFinite(record[key])) {
      return Math.max(0, record[key] as number);
    }
  }
  return null;
}

function booleanField(
  record: Record<string, unknown>,
  ...keys: string[]
): boolean | null {
  for (const key of keys) {
    if (typeof record[key] === "boolean") return record[key] as boolean;
  }
  return null;
}

function isMediaKind(value: string | null): value is AiAttachmentMediaKind {
  return (
    value === "image" ||
    value === "audio" ||
    value === "video" ||
    value === "file"
  );
}

function attachmentCapabilities(value: unknown): AiAttachmentCapability[] {
  if (!Array.isArray(value)) return [];
  return value.filter(
    (item): item is AiAttachmentCapability =>
      item === "save_as" || item === "favorite" || item === "preview" || item === "local_borrowed_read_only",
  );
}

function clampAiRect(rect: WindowRect, viewport: WindowViewport): WindowRect {
  return clampWindowRect(
    rect,
    AI_FLOATING_MIN_WIDTH,
    AI_FLOATING_MIN_HEIGHT,
    viewport,
  );
}
