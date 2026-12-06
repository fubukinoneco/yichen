import { useEffect, useLayoutEffect, useRef } from "react";
import type {
  ServerConversationMessage,
  ServerConversationThreadSummary,
} from "../../../../../.tmp/yichen-contracts/index.js";
import {
  type AiFloatingState,
  messageText,
} from "../../ai/ai-floating-state.js";
import { desktopConversationHistoryScope } from "../../ai/conversation-history-scope.js";
import type { FrameworkMessage } from "../../platform/framework-conversation-runtime.js";

export type ConversationVisibleMessage = Readonly<{
  id: string;
  authorId: string;
  authorName: string;
  body: string;
  isSelf: boolean;
  direction: "incoming" | "outgoing";
  createdAtUnixMs?: number;
}>;

/** Private projections are view-local and must never enter presence or room persistence. */
export type ConversationVisibleView = Readonly<{
  workspaceId: string;
  threadId: string;
  scope: "public_room" | "group" | "direct" | "personal_beichen";
  viewerOwnerId: string;
  selfMemberId: string;
  peerMemberId: string | null;
  /** Canonical framework membership supplied by the existing profile read. */
  assistantAuthorId?: string;
  latestMessages: ReadonlyArray<ConversationVisibleMessage>;
}>;

export type ConversationVisibleObserver = (
  view: ConversationVisibleView | null,
) => void;

/** Explicit world identities, not invented server membership for personal Beichen. */
export type ConversationVisibleOwnership = Readonly<{
  viewerOwnerId: string;
  selfAuthorId: string;
  assistantAuthorId: string;
}>;

export function projectVisibleServerConversation(
  options: Readonly<{
    active: boolean;
    workspaceId: string;
    selfMemberId: string | null;
    assistantAuthorId?: string;
    thread: ServerConversationThreadSummary | null;
    messages: ReadonlyArray<ServerConversationMessage>;
  }>,
): ConversationVisibleView | null {
  const { active, workspaceId, selfMemberId, thread, messages } = options;
  if (!active || selfMemberId === null || thread === null) return null;
  const peer = thread.kind === "direct" ? thread.peer_member_id : null;
  if (thread.kind === "direct" && peer === null) return null;
  const seen = new Set<string>();
  const latestMessages: ConversationVisibleMessage[] = [];
  const limit = thread.kind === "direct" ? 2 : 32;
  for (
    let index = messages.length - 1;
    index >= Math.max(0, messages.length - 60);
    index -= 1
  ) {
    const message = messages[index];
    if (message === undefined || message.thread_id !== thread.thread_id)
      continue;
    if (
      thread.kind === "direct" &&
      message.author_member_id !== selfMemberId &&
      message.author_member_id !== peer
    )
      continue;
    if (seen.has(message.author_member_id)) continue;
    seen.add(message.author_member_id);
    const isSelf = message.author_member_id === selfMemberId;
    latestMessages.push({
      id: message.message_id,
      authorId: message.author_member_id,
      authorName: message.author_display_name,
      body: message.body_text,
      isSelf,
      direction: isSelf ? "outgoing" : "incoming",
      createdAtUnixMs: message.created_at_unix_ms,
    });
    if (latestMessages.length === limit) break;
  }
  return {
    workspaceId,
    threadId: thread.thread_id,
    scope: thread.kind,
    viewerOwnerId: selfMemberId,
    selfMemberId,
    peerMemberId: peer,
    ...(options.assistantAuthorId === undefined
      ? {}
      : { assistantAuthorId: options.assistantAuthorId }),
    latestMessages: latestMessages.reverse(),
  };
}

export function projectVisibleAiConversation(
  options: Readonly<{
    active: boolean;
    workspaceId: string;
    ownership: ConversationVisibleOwnership | undefined;
    state: Pick<
      AiFloatingState,
      | "historyScope"
      | "activeSessionId"
      | "conversationView"
      | "messages"
      | "activeRequestId"
      | "pendingRequestIds"
      | "assistantName"
    >;
  }>,
): ConversationVisibleView | null {
  const { active, workspaceId, ownership, state } = options;
  if (
    !active ||
    ownership === undefined ||
    state.conversationView !== "conversation" ||
    state.activeSessionId === null ||
    state.historyScope !==
      desktopConversationHistoryScope(ownership.viewerOwnerId, workspaceId)
  )
    return null;
  const seen = new Set<string>();
  const latestMessages: ConversationVisibleMessage[] = [];
  for (
    let index = state.messages.length - 1;
    index >= Math.max(0, state.messages.length - 60);
    index -= 1
  ) {
    const message = state.messages[index];
    if (message === undefined || message.role === "system" || seen.has(message.role)) continue;
    if (
      message.role === "assistant" &&
      (message.requestId === state.activeRequestId ||
        state.pendingRequestIds.includes(message.requestId))
    )
      continue;
    const body = messageText(message);
    if (body.trim() === "") continue;
    seen.add(message.role);
    const isSelf = message.role === "user";
    latestMessages.push({
      id: message.id,
      authorId: isSelf ? ownership.selfAuthorId : ownership.assistantAuthorId,
      authorName: isSelf ? "我" : state.assistantName,
      body,
      isSelf,
      direction: isSelf ? "outgoing" : "incoming",
      ...(message.createdAtUnixMs === undefined
        ? {}
        : { createdAtUnixMs: message.createdAtUnixMs }),
    });
    if (latestMessages.length === 2) break;
  }
  return {
    workspaceId,
    threadId: state.activeSessionId,
    scope: "personal_beichen",
    viewerOwnerId: ownership.viewerOwnerId,
    selfMemberId: ownership.selfAuthorId,
    peerMemberId: ownership.assistantAuthorId,
    latestMessages: latestMessages.reverse(),
  };
}

export function projectVisibleRemoteBeichenConversation(
  options: Readonly<{
    active: boolean;
    workspaceId: string;
    ownership: ConversationVisibleOwnership | undefined;
    assistantName: string;
    messages: ReadonlyArray<FrameworkMessage>;
  }>,
): ConversationVisibleView | null {
  const { active, workspaceId, ownership, assistantName, messages } = options;
  if (!active || ownership === undefined) return null;
  const sessionId = messages.at(-1)?.session_id;
  const seen = new Set<string>();
  const latestMessages: ConversationVisibleMessage[] = [];
  for (
    let index = messages.length - 1;
    index >= Math.max(0, messages.length - 60);
    index -= 1
  ) {
    const message = messages[index];
    if (
      message === undefined ||
      message.session_id !== sessionId ||
      seen.has(message.role) ||
      message.text.trim() === ""
    )
      continue;
    seen.add(message.role);
    const isSelf = message.role === "user";
    latestMessages.push({
      id: message.message_id,
      authorId: isSelf ? ownership.selfAuthorId : ownership.assistantAuthorId,
      authorName: isSelf ? "我" : assistantName,
      body: message.text,
      isSelf,
      direction: isSelf ? "outgoing" : "incoming",
      createdAtUnixMs: message.created_at_unix_ms,
    });
    if (latestMessages.length === 2) break;
  }
  return {
    workspaceId,
    threadId: sessionId ?? "framework.beichen",
    scope: "personal_beichen",
    viewerOwnerId: ownership.viewerOwnerId,
    selfMemberId: ownership.selfAuthorId,
    peerMemberId: ownership.assistantAuthorId,
    latestMessages: latestMessages.reverse(),
  };
}

function sameContext(
  left: ConversationVisibleView,
  right: ConversationVisibleView,
): boolean {
  return (
    left.workspaceId === right.workspaceId &&
    left.threadId === right.threadId &&
    left.scope === right.scope &&
    left.viewerOwnerId === right.viewerOwnerId &&
    left.selfMemberId === right.selfMemberId &&
    left.peerMemberId === right.peerMemberId &&
    left.assistantAuthorId === right.assistantAuthorId
  );
}

export function sameVisibleConversation(
  left: ConversationVisibleView | null | undefined,
  right: ConversationVisibleView | null | undefined,
): boolean {
  if (left === right) return true;
  if (
    left === null ||
    right === null ||
    left === undefined ||
    right === undefined ||
    !sameContext(left, right)
  )
    return false;
  return (
    left.latestMessages.length === right.latestMessages.length &&
    left.latestMessages.every((message, index) => {
      const other = right.latestMessages[index];
      return (
        other !== undefined &&
        message.id === other.id &&
        message.authorId === other.authorId &&
        message.authorName === other.authorName &&
        message.body === other.body &&
        message.isSelf === other.isSelf &&
        message.direction === other.direction &&
        message.createdAtUnixMs === other.createdAtUnixMs
      );
    })
  );
}

/** Undefined delegates observation to the mounted personal-Beichen child. */
export function useVisibleConversationObserver(
  observer: ConversationVisibleObserver | undefined,
  view: ConversationVisibleView | null | undefined,
): void {
  const previous = useRef<Readonly<{
    observer: ConversationVisibleObserver | undefined;
    view: ConversationVisibleView | null | undefined;
  }> | null>(null);
  useLayoutEffect(() => {
    const last = previous.current;
    if (last?.observer !== observer) last?.observer?.(null);
    if (
      last?.view !== null &&
      last?.view !== undefined &&
      (view === null || view === undefined || !sameContext(last.view, view))
    )
      observer?.(null);
  }, [observer, view]);
  useEffect(() => {
    const last = previous.current;
    if (
      view !== undefined &&
      observer !== undefined &&
      (last?.observer !== observer || !sameVisibleConversation(last.view, view))
    ) {
      observer(view);
    }
    previous.current = { observer, view };
  }, [observer, view]);
  useEffect(
    () => () => {
      previous.current?.observer?.(null);
      previous.current = null;
    },
    [],
  );
}
