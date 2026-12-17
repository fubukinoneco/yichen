import type {
  ServerConversationDirectoryPage,
  ServerConversationGroupDissolveResult,
  ServerConversationGroupSummary,
  ServerConversationGroupsPage,
  ServerConversationMessage,
  ServerConversationMessagePage,
  ServerConversationMessageSendResult,
  ServerConversationMessageTarget,
  ServerConversationPresence,
  ServerConversationPresenceDraft,
  ServerConversationPresenceUpdateResult,
  ServerConversationReadResult,
  ServerConversationThreadMembersPage,
  ServerConversationThreadPage,
  ServerConversationThreadSummary,
  WorkspaceRemoteCapabilityInvokeResult,
} from "../../../../.tmp/yichen-contracts/index.js";
import { invokeConversationRead } from "./conversation-read-authority.js";
import {
  isConversationContent,
  conversationContentLegacyBody,
  type ConversationContentV1,
  type ConversationContentCapabilitiesV1,
  readConversationContent,
  readConversationContentMessage,
  readConversationContentCapabilities,
  canonicalConversationJson,
} from "./conversation-content.js";
import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";
import type { ConversationDisplayCache, ConversationDisplayCacheEntry } from "./conversation-history-window.js";
import { readConversationResponsePart } from "./conversation-response-part.js";
import {
  conversationFileLegacyBody,
  type ConversationFileAttachmentV1,
  type ConversationFileMetadataPageV1,
  type ConversationFilesCapabilitiesV1,
} from "./conversation-media-runtime.js";
import { parseServerRoster } from "./workspace-roster-runtime.js";
import {
  readGuestConversationActors,
  type GuestConversationActor,
} from "./guest-conversation-actors.js";
import {
  type FrameworkOutputMetadata,
  type FrameworkRunPage,
  hasValidFrameworkOutputMetadata,
  readFrameworkRunPageFields,
} from "./framework-conversation-runtime.js";
import {
  type RemoteMutationKeyLease,
  type RemoteWorkspaceConnectionState,
  remoteCapabilityRuntime,
  type WorkspaceCapabilityRuntimePort,
} from "./remote-capability-runtime.js";

export type ServerConversationHistoryMessage = ServerConversationMessage &
  FrameworkOutputMetadata & Readonly<{ content?: ConversationContentV1; files?: readonly ConversationFileAttachmentV1[] }>;
export type ServerConversationHistoryPage = Omit<
  ServerConversationMessagePage,
  "messages"
> &
  FrameworkRunPage &
  Readonly<{
    messages: ServerConversationHistoryMessage[];
  }>;

export const SERVER_CONVERSATION_CONTENT_ID = "server.conversation";
export const CONVERSATION_DIRECTORY_ACTION = "conversation.directory";
export const CONVERSATION_THREADS_LIST_ACTION = "conversation.threads_list";
export const CONVERSATION_MESSAGES_LIST_ACTION = "conversation.messages_list";
export const CONVERSATION_MESSAGE_SEND_ACTION = "conversation.message_send";
export const CONVERSATION_READ_UPDATE_ACTION = "conversation.read_update";
export const CONVERSATION_PRESENCE_UPDATE_ACTION =
  "conversation.presence_update";
export const CONVERSATION_GROUP_CREATE_ACTION = "conversation.group_create";
export const CONVERSATION_GROUP_DISSOLVE_ACTION = "conversation.group_dissolve";
export const CONVERSATION_THREAD_MEMBERS_ACTION = "conversation.thread_members";
export const CONVERSATION_GROUP_MANAGE_LIST_ACTION =
  "conversation.group_manage_list";
export const CONVERSATION_GROUP_MANAGE_DISSOLVE_ACTION =
  "conversation.group_manage_dissolve";

export type DirectoryOptions = Readonly<{
  afterMemberId?: string | null;
  limit?: number;
}>;

export type ServerConversationDirectorySnapshot = ServerConversationDirectoryPage &
  Readonly<{ current_business_account_id?: string }>;

export type ThreadListOptions = Readonly<{
  snapshotWorkspaceEventSequence?: number | null;
  beforeWorkspaceEventSequence?: number | null;
  beforeThreadId?: string | null;
  limit?: number;
}>;

export type MessageListOptions = Readonly<{
  beforeThreadSequence?: number | null;
  limit?: number;
  runCursor?: number | null;
  runRequestIds?: ReadonlyArray<string>;
}>;

export type MessageSendInput = Readonly<{
  target: ServerConversationMessageTarget;
  replyToMessageId?: string | null;
  bodyText: string;
}>;
export type ContentMessageSendInput = Readonly<{
  target: ServerConversationMessageTarget;
  replyToMessageId?: string | null;
  content: ConversationContentV1;
}>;
export type FileMessageSendInput = Readonly<{
  target: ServerConversationMessageTarget;
  replyToMessageId?: string | null;
  text: string;
  files: readonly ConversationFileAttachmentV1[];
}>;
export type ServerConversationContentSendResult = Omit<ServerConversationMessageSendResult,"message"> & Readonly<{message:ServerConversationHistoryMessage}>;

export type GroupCreateInput = Readonly<{
  displayName: string;
  memberIds: ReadonlyArray<string>;
}>;

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isString(value: unknown): value is string {
  return typeof value === "string";
}

const LOWER_HEX_32 = /^(?!0{32}$)[0-9a-f]{32}$/;
const ROLE_ID = /^[a-z0-9_]{1,64}$/;
const MIN_PRESENCE_TTL_MS = 10_000;
const MAX_PRESENCE_TTL_MS = 300_000;

function isIdentifier(value: unknown): value is string {
  return isString(value) && LOWER_HEX_32.test(value);
}

function isVisible(
  value: unknown,
  maximum: number,
  allowEmpty = false,
): value is string {
  if (!isString(value)) return false;
  const length = Array.from(value).length;
  return (
    (allowEmpty || value.trim().length > 0) &&
    length <= maximum &&
    !hasForbiddenControl(value, false)
  );
}

function hasForbiddenControl(value: string, allowWhitespace: boolean): boolean {
  for (const character of value) {
    const code = character.codePointAt(0) ?? 0;
    if (code === 127) return true;
    if (
      code < 32 &&
      !(allowWhitespace && (code === 9 || code === 10 || code === 13))
    ) {
      return true;
    }
  }
  return false;
}

function isSequence(value: unknown): value is number {
  return Number.isSafeInteger(value) && Number(value) >= 0;
}

function isPositiveSequence(value: unknown): value is number {
  return isSequence(value) && value > 0;
}

function isPresence(value: unknown): value is ServerConversationPresence {
  if (!isRecord(value)) return false;
  const lifetime =
    typeof value.expires_at_unix_ms === "number" &&
    typeof value.updated_at_unix_ms === "number"
      ? value.expires_at_unix_ms - value.updated_at_unix_ms
      : Number.NaN;
  return (
    (value.state === "available" ||
      value.state === "focusing" ||
      value.state === "busy" ||
      value.state === "away") &&
    isVisible(value.status_text, 80, true) &&
    isPositiveSequence(value.updated_at_unix_ms) &&
    isPositiveSequence(value.expires_at_unix_ms) &&
    Number.isSafeInteger(lifetime) &&
    lifetime >= MIN_PRESENCE_TTL_MS &&
    lifetime <= MAX_PRESENCE_TTL_MS &&
    (value.pixel_room === undefined ||
      value.pixel_room === null ||
      isPixelRoomProjection(value.pixel_room))
  );
}

function isPixelRoomProjection(value: unknown): boolean {
  if (!isRecord(value)) return false;
  const furniture = value.furniture_id;
  return (
    Number.isSafeInteger(value.x_per_mille) &&
    Number(value.x_per_mille) >= 70 &&
    Number(value.x_per_mille) <= 930 &&
    Number.isSafeInteger(value.y_per_mille) &&
    Number(value.y_per_mille) >= 480 &&
    Number(value.y_per_mille) <= 840 &&
    (value.activity === "moving" ||
      value.activity === "status" ||
      value.activity === "furniture") &&
    (value.activity === "furniture"
      ? furniture === "bookshelf" ||
        furniture === "desk" ||
        furniture === "sofa" ||
        furniture === "tea_table"
      : furniture === null)
  );
}

function normalizePresence(
  value: ServerConversationPresence,
): ServerConversationPresence {
  return {
    ...value,
    pixel_room: value.pixel_room ?? null,
  };
}

function isMessage(value: unknown): value is ServerConversationMessage {
  return (
    isRecord(value) &&
    isIdentifier(value.message_id) &&
    isIdentifier(value.thread_id) &&
    isIdentifier(value.author_member_id) &&
    isVisible(value.author_display_name, 128) &&
    isString(value.author_role_id) &&
    ROLE_ID.test(value.author_role_id) &&
    isVisible(value.author_role_label, 128) &&
    (value.author_role_kind === "core_administrator" ||
      value.author_role_kind === "administrator" ||
      value.author_role_kind === "member" ||
      value.author_role_kind === "custom") &&
    (value.reply_to_message_id === null ||
      isIdentifier(value.reply_to_message_id)) &&
    isString(value.body_text) &&
    value.body_text.trim().length > 0 &&
    Array.from(value.body_text).length <= 4_000 &&
    new TextEncoder().encode(value.body_text).byteLength <= 16_000 &&
    !hasForbiddenControl(value.body_text, true) &&
    (value.content === undefined ||
      (isConversationContent(value.content) &&
        conversationContentLegacyBody(value.content) === value.body_text)) &&
    hasValidFrameworkOutputMetadata(value) &&
    isPositiveSequence(value.thread_sequence) &&
    isPositiveSequence(value.workspace_event_sequence) &&
    isPositiveSequence(value.created_at_unix_ms)
  );
}

const RESPONSE_FIELDS = [
  "response_id", "response_ordinal", "response_segment_count",
  "response_delivery_status", "response_error_code",
] as const satisfies readonly (keyof FrameworkOutputMetadata)[];

// Delivery observations are outside the strict content DTO. Never let them
// replace the original body, sender, media, or pagination identity.
function withDeliveryObservation(message: ServerConversationHistoryMessage, parts: unknown): ServerConversationHistoryMessage {
  const row = { ...message };
  for (const key of RESPONSE_FIELDS) delete row[key];
  if (!isRecord(parts) || !Object.hasOwn(parts, row.message_id)) return row;
  const part = parts[message.message_id];
  if (row.author_role_id === "guest_framework") return { ...row, ...readConversationResponsePart(part) };
  if (row.author_role_id !== "framework") return row;
  if (!isRecord(part) || typeof part.response_id !== "string" || !hasValidFrameworkOutputMetadata(part))
    return row;
  const metadata = Object.fromEntries(
    RESPONSE_FIELDS.filter((key) => Object.hasOwn(part, key)).map((key) => [key, part[key]]),
  );
  return { ...row, ...metadata };
}

function isThreadSummary(
  value: unknown,
): value is ServerConversationThreadSummary {
  return (
    isRecord(value) &&
    isIdentifier(value.thread_id) &&
    (value.kind === "public_room" ||
      value.kind === "direct" ||
      value.kind === "group") &&
    isVisible(value.display_name, 128) &&
    (((value.kind === "public_room" || value.kind === "group") &&
      value.peer_member_id === null &&
      value.peer_role_id === null &&
      value.peer_role_label === null) ||
      (value.kind === "direct" &&
        isIdentifier(value.peer_member_id) &&
        isString(value.peer_role_id) &&
        ROLE_ID.test(value.peer_role_id) &&
        isVisible(value.peer_role_label, 128))) &&
    isSequence(value.latest_thread_sequence) &&
    isSequence(value.latest_workspace_event_sequence) &&
    isSequence(value.last_read_thread_sequence) &&
    isSequence(value.unread_count) &&
    value.last_read_thread_sequence <= value.latest_thread_sequence &&
    value.unread_count ===
      value.latest_thread_sequence - value.last_read_thread_sequence &&
    (value.latest_thread_sequence === 0) ===
      (value.latest_workspace_event_sequence === 0) &&
    isVisible(value.last_message_preview, 240, true) &&
    isPositiveSequence(value.updated_at_unix_ms)
  );
}

function payload(
  result: WorkspaceRemoteCapabilityInvokeResult,
  action: string,
  field: string,
): unknown {
  if (
    result.content_id !== SERVER_CONVERSATION_CONTENT_ID ||
    result.action !== action ||
    !isRecord(result.data) ||
    !(field in result.data)
  ) {
    throw new Error(
      "Server conversation returned an invalid response envelope",
    );
  }
  return result.data[field];
}

function parseDirectory(
  value: unknown,
  afterMemberId: string | null,
): ServerConversationDirectoryPage {
  if (
    !isRecord(value) ||
    value.public_history_visibility !== "all_active_members" ||
    !Array.isArray(value.members) ||
    !value.members.every(
      (member) =>
        isRecord(member) &&
        isIdentifier(member.member_id) &&
        isVisible(member.display_name, 128) &&
        isString(member.role_id) &&
        ROLE_ID.test(member.role_id) &&
        isVisible(member.role_label, 128) &&
        typeof member.is_self === "boolean" &&
        (member.presence === null || isPresence(member.presence)),
    ) ||
    value.members.length > 100 ||
    value.members.some(
      (member, index, members) =>
        index > 0 &&
        isRecord(member) &&
        isRecord(members[index - 1]) &&
        String(members[index - 1]?.member_id) >= String(member.member_id),
    ) ||
    !(
      value.next_after_member_id === null ||
      isIdentifier(value.next_after_member_id)
    ) ||
    (value.next_after_member_id !== null && value.members.length === 0) ||
    (afterMemberId !== null &&
      value.members.some(
        (member) =>
          isRecord(member) && String(member.member_id) <= afterMemberId,
      )) ||
    (value.next_after_member_id !== null &&
      value.next_after_member_id !==
        (value.members.at(-1) as Record<string, unknown> | undefined)
          ?.member_id)
  ) {
    throw new Error("Server conversation returned an invalid member directory");
  }
  const page = value as unknown as ServerConversationDirectoryPage;
  return {
    ...page,
    members: page.members.map((member) => ({
      ...member,
      presence:
        member.presence === null ? null : normalizePresence(member.presence),
    })),
  };
}

function threadViolatesRequestedCursor(
  thread: ServerConversationThreadSummary,
  options: ThreadListOptions,
): boolean {
  const beforeEvent = options.beforeWorkspaceEventSequence;
  const beforeThread = options.beforeThreadId;
  if (beforeEvent === undefined || beforeEvent === null) return false;
  if (beforeThread === undefined || beforeThread === null) return true;
  return (
    thread.latest_workspace_event_sequence > beforeEvent ||
    (thread.latest_workspace_event_sequence === beforeEvent &&
      thread.thread_id <= beforeThread)
  );
}

function parseThreadPage(
  value: unknown,
  options: ThreadListOptions,
): ServerConversationThreadPage {
  if (
    !isRecord(value) ||
    !Array.isArray(value.threads) ||
    !value.threads.every(isThreadSummary) ||
    !isSequence(value.snapshot_workspace_event_sequence) ||
    value.threads.some(
      (thread) =>
        isThreadSummary(thread) &&
        thread.latest_workspace_event_sequence >
          Number(value.snapshot_workspace_event_sequence),
    ) ||
    value.threads.length > 64 ||
    new Set(
      value.threads.map((thread) =>
        isRecord(thread) ? thread.thread_id : null,
      ),
    ).size !== value.threads.length ||
    value.threads.some((thread, index, threads) => {
      if (index === 0 || !isThreadSummary(thread)) return false;
      const previous = threads[index - 1];
      return (
        isThreadSummary(previous) &&
        (previous.latest_workspace_event_sequence <
          thread.latest_workspace_event_sequence ||
          (previous.latest_workspace_event_sequence ===
            thread.latest_workspace_event_sequence &&
            previous.thread_id >= thread.thread_id))
      );
    }) ||
    !(
      value.next_before_workspace_event_sequence === null ||
      isSequence(value.next_before_workspace_event_sequence)
    ) ||
    (isSequence(value.next_before_workspace_event_sequence) &&
      value.next_before_workspace_event_sequence >
        Number(value.snapshot_workspace_event_sequence)) ||
    !(
      value.next_before_thread_id === null ||
      isIdentifier(value.next_before_thread_id)
    ) ||
    (value.next_before_workspace_event_sequence === null) !==
      (value.next_before_thread_id === null) ||
    (value.next_before_thread_id !== null && value.threads.length === 0) ||
    (options.snapshotWorkspaceEventSequence !== undefined &&
      options.snapshotWorkspaceEventSequence !== null &&
      value.snapshot_workspace_event_sequence !==
        options.snapshotWorkspaceEventSequence) ||
    value.threads.some(
      (thread) =>
        isThreadSummary(thread) &&
        threadViolatesRequestedCursor(thread, options),
    ) ||
    (value.next_before_thread_id !== null &&
      (value.next_before_workspace_event_sequence !==
        (value.threads.at(-1) as ServerConversationThreadSummary | undefined)
          ?.latest_workspace_event_sequence ||
        value.next_before_thread_id !==
          (value.threads.at(-1) as ServerConversationThreadSummary | undefined)
            ?.thread_id))
  ) {
    throw new Error("Server conversation returned an invalid thread page");
  }
  return value as unknown as ServerConversationThreadPage;
}

function parseMessagePage(
  value: unknown,
  expectedThreadId: string,
  options: MessageListOptions,
): ServerConversationMessagePage {
  if (
    !isRecord(value) ||
    !isIdentifier(value.thread_id) ||
    value.thread_id !== expectedThreadId ||
    !Array.isArray(value.messages) ||
    !value.messages.every(isMessage) ||
    value.messages.length > 100 ||
    new Set(value.messages.map((message) => message.message_id)).size !== value.messages.length ||
    (options.beforeThreadSequence !== undefined &&
      options.beforeThreadSequence !== null &&
      value.messages.some(
        (message) =>
          isMessage(message) &&
          message.thread_sequence >= Number(options.beforeThreadSequence),
      )) ||
    value.messages.some(
      (message, index, messages) =>
        isMessage(message) &&
        (message.thread_id !== value.thread_id ||
          (index > 0 &&
            isMessage(messages[index - 1]) &&
            Number(messages[index - 1]?.thread_sequence ?? 0) >=
              message.thread_sequence)),
    ) ||
    !(
      value.next_before_thread_sequence === null ||
      isPositiveSequence(value.next_before_thread_sequence)
    ) ||
    (value.next_before_thread_sequence !== null &&
      value.messages.length === 0) ||
    (value.next_before_thread_sequence !== null &&
      value.next_before_thread_sequence !==
        (value.messages.at(0) as ServerConversationMessage | undefined)
          ?.thread_sequence)
  ) {
    throw new Error("Server conversation returned an invalid message page");
  }
  return value as unknown as ServerConversationMessagePage;
}

function parseSendResult(
  value: unknown,
  expectedTarget: ServerConversationMessageTarget,
): ServerConversationMessageSendResult {
  if (
    !isRecord(value) ||
    !isThreadSummary(value.thread) ||
    !isMessage(value.message) ||
    value.thread.thread_id !== value.message.thread_id ||
    value.thread.latest_thread_sequence !== value.message.thread_sequence ||
    value.thread.latest_workspace_event_sequence !==
      value.message.workspace_event_sequence ||
    (expectedTarget.kind === "public_room"
      ? value.thread.kind !== "public_room"
      : expectedTarget.kind === "group"
        ? value.thread.kind !== "group" ||
          value.thread.thread_id !== expectedTarget.thread_id
        : value.thread.kind !== "direct" ||
          (expectedTarget.kind === "direct_thread"
            ? value.thread.thread_id !== expectedTarget.thread_id
            : value.thread.peer_member_id !== expectedTarget.member_id))
  ) {
    throw new Error("Server conversation returned an invalid send result");
  }
  return value as unknown as ServerConversationMessageSendResult;
}

function parseReadResult(
  value: unknown,
  expectedThreadId: string,
): ServerConversationReadResult {
  if (
    !isRecord(value) ||
    !isIdentifier(value.thread_id) ||
    value.thread_id !== expectedThreadId ||
    !isSequence(value.last_read_thread_sequence)
  ) {
    throw new Error("Server conversation returned an invalid read cursor");
  }
  return value as unknown as ServerConversationReadResult;
}

function parsePresenceResult(
  value: unknown,
): ServerConversationPresenceUpdateResult {
  if (
    !isRecord(value) ||
    !isIdentifier(value.member_id) ||
    !(value.presence === null || isPresence(value.presence))
  ) {
    throw new Error("Server conversation returned an invalid presence update");
  }
  const result = value as unknown as ServerConversationPresenceUpdateResult;
  return {
    ...result,
    presence:
      result.presence === null ? null : normalizePresence(result.presence),
  };
}

async function mutation<T>(
  capabilityRuntime: WorkspaceCapabilityRuntimePort,
  workspaceId: string,
  action: string,
  signatureData: Record<string, unknown>,
  lease: RemoteMutationKeyLease,
  parse: (value: unknown) => T,
): Promise<T> {
  const signature = JSON.stringify({ workspaceId, action, ...signatureData });
  const mutationId = lease.keyFor(signature);
  const result = await capabilityRuntime.invoke({
    workspace_id: workspaceId,
    content_id: SERVER_CONVERSATION_CONTENT_ID,
    action,
    effect: "mutation",
    idempotency_key: mutationId,
    arguments: { mutation_id: mutationId, ...signatureData },
  });
  const parsed = parse(payload(result, action, "result"));
  lease.clear();
  return parsed;
}

function parseGroupSummary(value: unknown): ServerConversationGroupSummary {
  if (
    !isRecord(value) ||
    !isIdentifier(value.thread_id) ||
    !isIdentifier(value.creator_member_id) ||
    !isVisible(value.display_name, 128) ||
    !isSequence(value.member_count) ||
    value.member_count > 100 ||
    !isPositiveSequence(value.created_at_unix_ms)
  ) {
    throw new Error("Server conversation returned an invalid group");
  }
  return value as unknown as ServerConversationGroupSummary;
}

function parseDissolveResult(
  value: unknown,
  threadId: string,
): ServerConversationGroupDissolveResult {
  if (
    !isRecord(value) ||
    value.thread_id !== threadId ||
    !isIdentifier(value.thread_id) ||
    !isPositiveSequence(value.dissolved_at_unix_ms)
  ) {
    throw new Error(
      "Server conversation returned an invalid group dissolution",
    );
  }
  return value as unknown as ServerConversationGroupDissolveResult;
}

function parseThreadMembers(
  value: unknown,
  threadId: string,
  afterMemberId: string | null,
): ServerConversationThreadMembersPage {
  if (
    !isRecord(value) ||
    value.thread_id !== threadId ||
    !isIdentifier(value.thread_id) ||
    !["public_room", "group", "direct"].includes(String(value.kind)) ||
    (value.kind === "group"
      ? !isIdentifier(value.creator_member_id)
      : value.creator_member_id !== null)
  ) {
    throw new Error("Server conversation returned an invalid participant page");
  }
  const directory = parseDirectory(
    {
      members: value.members,
      next_after_member_id: value.next_after_member_id,
      public_history_visibility: "all_active_members",
    },
    afterMemberId,
  );
  return {
    ...(value as unknown as ServerConversationThreadMembersPage),
    members: directory.members,
  };
}

function parseGroups(
  value: unknown,
  afterThreadId: string | null,
): ServerConversationGroupsPage {
  if (
    !isRecord(value) ||
    !Array.isArray(value.groups) ||
    value.groups.length > 64 ||
    !(
      value.next_after_thread_id === null ||
      isIdentifier(value.next_after_thread_id)
    )
  ) {
    throw new Error("Server conversation returned an invalid group page");
  }
  const groups = value.groups.map(parseGroupSummary);
  if (
    groups.some(
      (group, index) =>
        (afterThreadId !== null && group.thread_id <= afterThreadId) ||
        (index > 0 && (groups[index - 1]?.thread_id ?? "") >= group.thread_id),
    ) ||
    (value.next_after_thread_id !== null &&
      value.next_after_thread_id !== groups.at(-1)?.thread_id)
  ) {
    throw new Error("Server conversation returned an invalid group cursor");
  }
  return {
    groups,
    next_after_thread_id: value.next_after_thread_id as string | null,
  };
}

export interface ServerConversationRuntimePort {
  fileCapabilities?(workspaceId: string): Promise<ConversationFilesCapabilitiesV1 | null>;
  fileMetadata?(workspaceId: string, conversationId: string, messageIds: readonly string[]): Promise<ConversationFileMetadataPageV1>;
  sendFileMessage?(workspaceId: string, input: FileMessageSendInput, lease: RemoteMutationKeyLease): Promise<ServerConversationContentSendResult>;
  readDisplayCache?(workspaceId: string, conversationId: string): Promise<ConversationDisplayCache<ServerConversationHistoryMessage>>;
  listDisplayCache?(workspaceId: string): Promise<readonly ConversationDisplayCacheEntry[]>;
  writeDisplayCache?(workspaceId: string, conversationId: string, expectedBinding: string, messages: readonly ServerConversationHistoryMessage[], displayTitle: string, conversationKind: ConversationDisplayCacheEntry["conversation_kind"]): Promise<void>;
  contentCapabilities?(workspaceId: string): Promise<ConversationContentCapabilitiesV1 | null>;
  contentMessages?(workspaceId: string,threadId: string,options?: MessageListOptions): Promise<ServerConversationHistoryPage>;
  sendContentMessage?(workspaceId: string,input: ContentMessageSendInput,lease: RemoteMutationKeyLease): Promise<ServerConversationContentSendResult>;
  roster?(
    workspaceId: string,
    afterActorId?: string | null,
  ): Promise<
    import("../../../../.tmp/yichen-contracts/index.js").ServerConversationRosterPage
  >;
  guestActors?(workspaceId: string): Promise<GuestConversationActor[]>;
  readonly connectionState?: RemoteWorkspaceConnectionState | undefined;
  readonly supportsHostGroupManagement?: boolean;
  createGroup?(
    workspaceId: string,
    input: GroupCreateInput,
    lease: RemoteMutationKeyLease,
  ): Promise<ServerConversationGroupSummary>;
  dissolveGroup?(
    workspaceId: string,
    threadId: string,
    lease: RemoteMutationKeyLease,
  ): Promise<ServerConversationGroupDissolveResult>;
  threadMembers?(
    workspaceId: string,
    threadId: string,
    options?: DirectoryOptions,
  ): Promise<ServerConversationThreadMembersPage>;
  manageGroups?(
    workspaceId: string,
    options?: Readonly<{ afterThreadId?: string | null; limit?: number }>,
  ): Promise<ServerConversationGroupsPage>;
  manageDissolveGroup?(
    workspaceId: string,
    threadId: string,
    lease: RemoteMutationKeyLease,
  ): Promise<ServerConversationGroupDissolveResult>;
  directory(
    workspaceId: string,
    options?: DirectoryOptions,
  ): Promise<ServerConversationDirectorySnapshot>;
  threads(
    workspaceId: string,
    options?: ThreadListOptions,
  ): Promise<ServerConversationThreadPage>;
  messages(
    workspaceId: string,
    threadId: string,
    options?: MessageListOptions,
  ): Promise<ServerConversationHistoryPage>;
  sendMessage(
    workspaceId: string,
    input: MessageSendInput,
    lease: RemoteMutationKeyLease,
  ): Promise<ServerConversationMessageSendResult>;
  markRead(
    workspaceId: string,
    threadId: string,
    lastReadThreadSequence: number,
    lease: RemoteMutationKeyLease,
  ): Promise<ServerConversationReadResult>;
  updatePresence(
    workspaceId: string,
    presence: ServerConversationPresenceDraft | null,
    lease: RemoteMutationKeyLease,
  ): Promise<ServerConversationPresenceUpdateResult>;
}

export function createServerConversationRuntime(
  capabilityRuntime: WorkspaceCapabilityRuntimePort,
  localHost = false,
): ServerConversationRuntimePort {
  const discoveries=new Map<string,Promise<ConversationContentCapabilitiesV1|null>>();
  const fileDiscoveries = new Map<string, Promise<ConversationFilesCapabilitiesV1 | null>>();
  const contentCapabilities=(workspaceId:string):Promise<ConversationContentCapabilitiesV1|null> => {
    const existing=discoveries.get(workspaceId);
    if (existing !== undefined) return existing;
    const pending=invokeConversationRead(capabilityRuntime,{
      workspace_id:workspaceId,content_id:SERVER_CONVERSATION_CONTENT_ID,
      action:"conversation.content_capabilities",effect:"read_only",arguments:{},
    }).then((result) => readConversationContentCapabilities(payload(result,"conversation.content_capabilities","capabilities"))).catch((cause) => {
      if (cause instanceof DesktopRuntimeError && ["remote.capability_operation_unsupported","remote.unsupported_operation"].includes(cause.code)) return null;
      discoveries.delete(workspaceId);throw cause;
    });
    discoveries.set(workspaceId,pending);return pending;
  };
  const fileCapabilities = (workspaceId: string): Promise<ConversationFilesCapabilitiesV1 | null> => {
    const existing = fileDiscoveries.get(workspaceId);
    if (existing !== undefined) return existing;
    const action = "conversation.file_capabilities_v1";
    const pending = invokeConversationRead(capabilityRuntime, {
      workspace_id: workspaceId, content_id: SERVER_CONVERSATION_CONTENT_ID, action, effect: "read_only", arguments: {},
    }).then((result) => {
      const value = payload(result, action, "capabilities");
      if (!isRecord(value) || value.version !== 1 || value.capability !== "conversation.files.v1" ||
        value.max_file_bytes !== 32 * 1024 * 1024 || value.max_files !== 4) throw new Error("Invalid conversation file capabilities");
      return value as unknown as ConversationFilesCapabilitiesV1;
    }).catch((cause) => {
      if (cause instanceof DesktopRuntimeError && ["remote.capability_operation_unsupported", "remote.unsupported_operation"].includes(cause.code)) return null;
      fileDiscoveries.delete(workspaceId);
      throw cause;
    });
    fileDiscoveries.set(workspaceId, pending);
    return pending;
  };
  return {
    contentCapabilities,
    fileCapabilities,
    async fileMetadata(workspaceId, conversationId, messageIds) {
      const action = "conversation.file_metadata_v1";
      const result = await invokeConversationRead(capabilityRuntime, {
        workspace_id: workspaceId, content_id: SERVER_CONVERSATION_CONTENT_ID, action, effect: "read_only",
        arguments: { conversation_id: conversationId, message_ids: messageIds },
      });
      const page = payload(result, action, "metadata") as ConversationFileMetadataPageV1;
      if (page.version !== 1 || page.conversation_id !== conversationId || !Array.isArray(page.messages)) throw new Error("Invalid conversation file metadata");
      return page;
    },
    async readDisplayCache(workspaceId, conversationId) {
      const result = await invokeDesktopCommand<
        Readonly<{ source_kind: "server"; workspace_id: string; conversation_id: string }>,
        ConversationDisplayCache<ServerConversationHistoryMessage>
      >("remote_human_display_cache_read", "remote_human.display_cache_read", {
        source_kind: "server", workspace_id: workspaceId, conversation_id: conversationId,
      });
      if (result.version !== 1 || result.messages.some((message) => !isMessage(message) || message.thread_id !== conversationId))
        throw new Error("Invalid cached conversation history");
      return result;
    },
    async listDisplayCache(workspaceId) {
      const result = await invokeDesktopCommand<
        Readonly<{ source_kind: "server"; workspace_id: string }>,
        Readonly<{ version: 1; conversations: readonly ConversationDisplayCacheEntry[] }>
      >("remote_human_display_cache_list", "remote_human.display_cache_list", { source_kind: "server", workspace_id: workspaceId });
      return result.conversations;
    },
    async writeDisplayCache(workspaceId, conversationId, expectedBinding, messages, displayTitle, conversationKind) {
      await invokeDesktopCommand("remote_human_display_cache_write", "remote_human.display_cache_write", {
        source_kind: "server", workspace_id: workspaceId, conversation_id: conversationId,
        expected_binding: expectedBinding, messages, display_title: displayTitle, conversation_kind: conversationKind,
      });
    },
    async sendFileMessage(workspaceId, input, lease) {
      return mutation(capabilityRuntime, workspaceId, "conversation.file_message_send_v1", {
        target: input.target, reply_to_message_id: input.replyToMessageId ?? null, text: input.text, files: input.files,
      }, lease, (raw) => {
        if (!isRecord(raw) || raw.version !== 1 || canonicalConversationJson(raw.files) !== canonicalConversationJson(input.files))
          throw new Error("Invalid conversation file send result");
        const parsed = parseSendResult(raw, input.target);
        if (parsed.message.body_text !== conversationFileLegacyBody(input.text, input.files) ||
          parsed.message.reply_to_message_id !== (input.replyToMessageId ?? null)) throw new Error("Conversation file send result changed");
        return { ...parsed, message: { ...parsed.message, files: input.files } };
      });
    },
    async contentMessages(workspaceId,threadId,options={}) {
      const action="conversation.content_messages_list_v1";
      const result=await invokeConversationRead(capabilityRuntime,{
        workspace_id:workspaceId,content_id:SERVER_CONVERSATION_CONTENT_ID,action,effect:"read_only",
        arguments:{thread_id:threadId,before_thread_sequence:options.beforeThreadSequence ?? null,limit:options.limit ?? 50,
          ...(options.runCursor == null ? {} : {run_cursor:options.runCursor}),
          ...(options.runRequestIds === undefined ? {} : {run_request_ids:options.runRequestIds})},
      });
      const raw=payload(result,action,"content_message_page");
      if (!isRecord(raw) || raw.version !== 1 || !Array.isArray(raw.messages)) throw new Error("Invalid conversation content page");
      const messages=raw.messages.map((value) => readConversationContentMessage(value,(entry):ServerConversationMessage => {
        if (!isMessage(entry)) throw new Error("Invalid conversation content message");
        return entry;
      },(entry) => entry.body_text));
      const page = parseMessagePage({ ...raw, messages }, threadId, options);
      const data = result.data as Record<string, unknown>;
      return {
        ...page,
        messages: messages.map((message) => withDeliveryObservation(message, data.message_parts)),
        ...readFrameworkRunPageFields(data),
      };
    },
    async sendContentMessage(workspaceId,input,lease) {
      if (await contentCapabilities(workspaceId) === null) throw new Error("Conversation media is unsupported");
      const content=readConversationContent(input.content);
      return mutation(capabilityRuntime,workspaceId,"conversation.content_message_send_v1",{
        target:input.target,reply_to_message_id:input.replyToMessageId ?? null,
        body_text:conversationContentLegacyBody(content),content,
      },lease,(raw) => {
        if (!isRecord(raw) || raw.version !== 1) throw new Error("Invalid conversation content send result");
        const message=readConversationContentMessage(raw.message,(entry):ServerConversationMessage => {
          if (!isMessage(entry)) throw new Error("Invalid conversation content send message");
          return entry;
        },(entry) => entry.body_text);
        if (canonicalConversationJson(message.content) !== canonicalConversationJson(content) ||
          message.reply_to_message_id !== (input.replyToMessageId ?? null)) throw new Error("Conversation content send result changed");
        const parsed=parseSendResult({...raw,message},input.target);
        return {...parsed,message};
      });
    },
    async roster(workspaceId, afterActorId = null) {
      const result = await invokeConversationRead(capabilityRuntime, {
        workspace_id: workspaceId,
        content_id: SERVER_CONVERSATION_CONTENT_ID,
        action: "conversation.roster",
        effect: "read_only",
        arguments: { after_actor_id: afterActorId, limit: 100 },
      });
      return parseServerRoster(
        payload(result, "conversation.roster", "roster"),
        workspaceId,
      );
    },
    guestActors: (workspaceId) =>
      readGuestConversationActors(capabilityRuntime, workspaceId),
    connectionState: capabilityRuntime.connectionState,
    supportsHostGroupManagement: localHost,
    createGroup(workspaceId, input, lease) {
      const memberIds = [...input.memberIds].sort();
      return mutation(
        capabilityRuntime,
        workspaceId,
        CONVERSATION_GROUP_CREATE_ACTION,
        { display_name: input.displayName.trim(), member_ids: memberIds },
        lease,
        (value) => {
          const group = parseGroupSummary(value);
          if (
            group.display_name !== input.displayName.trim() ||
            group.member_count !== memberIds.length + 1 ||
            memberIds.includes(group.creator_member_id)
          )
            throw new Error(
              "Server conversation returned a mismatched group creation",
            );
          return group;
        },
      );
    },
    dissolveGroup(workspaceId, threadId, lease) {
      return mutation(
        capabilityRuntime,
        workspaceId,
        CONVERSATION_GROUP_DISSOLVE_ACTION,
        { thread_id: threadId },
        lease,
        (value) => parseDissolveResult(value, threadId),
      );
    },
    async threadMembers(workspaceId, threadId, options = {}) {
      const result = await invokeConversationRead(capabilityRuntime, {
        workspace_id: workspaceId,
        content_id: SERVER_CONVERSATION_CONTENT_ID,
        action: CONVERSATION_THREAD_MEMBERS_ACTION,
        effect: "read_only",
        arguments: {
          thread_id: threadId,
          after_member_id: options.afterMemberId ?? null,
          limit: options.limit ?? 100,
        },
      });
      return parseThreadMembers(
        payload(result, CONVERSATION_THREAD_MEMBERS_ACTION, "member_page"),
        threadId,
        options.afterMemberId ?? null,
      );
    },
    async manageGroups(workspaceId, options = {}) {
      if (!localHost)
        throw new Error(
          "Group management requires the authenticated local-host entry",
        );
      const result = await invokeConversationRead(capabilityRuntime, {
        workspace_id: workspaceId,
        content_id: SERVER_CONVERSATION_CONTENT_ID,
        action: CONVERSATION_GROUP_MANAGE_LIST_ACTION,
        effect: "read_only",
        arguments: {
          after_thread_id: options.afterThreadId ?? null,
          limit: options.limit ?? 64,
        },
      });
      return parseGroups(
        payload(result, CONVERSATION_GROUP_MANAGE_LIST_ACTION, "group_page"),
        options.afterThreadId ?? null,
      );
    },
    manageDissolveGroup(workspaceId, threadId, lease) {
      if (!localHost)
        return Promise.reject(
          new Error(
            "Group management requires the authenticated local-host entry",
          ),
        );
      return mutation(
        capabilityRuntime,
        workspaceId,
        CONVERSATION_GROUP_MANAGE_DISSOLVE_ACTION,
        { thread_id: threadId },
        lease,
        (value) => parseDissolveResult(value, threadId),
      );
    },
    async directory(
      workspaceId: string,
      options: DirectoryOptions = {},
    ): Promise<ServerConversationDirectorySnapshot> {
      const result = await invokeConversationRead(capabilityRuntime, {
        workspace_id: workspaceId,
        content_id: SERVER_CONVERSATION_CONTENT_ID,
        action: CONVERSATION_DIRECTORY_ACTION,
        effect: "read_only",
        arguments: {
          after_member_id: options.afterMemberId ?? null,
          limit: options.limit ?? 100,
        },
      });
      const directory = parseDirectory(
        payload(result, CONVERSATION_DIRECTORY_ACTION, "directory"),
        options.afterMemberId ?? null,
      );
      const currentAccountId = isRecord(result.data)
        ? result.data.current_business_account_id
        : undefined;
      return {
        members: directory.members,
        next_after_member_id: directory.next_after_member_id,
        public_history_visibility: directory.public_history_visibility,
        ...(isVisible(currentAccountId, 128)
          ? { current_business_account_id: currentAccountId }
          : {}),
      };
    },

    async threads(
      workspaceId: string,
      options: ThreadListOptions = {},
    ): Promise<ServerConversationThreadPage> {
      const result = await invokeConversationRead(capabilityRuntime, {
        workspace_id: workspaceId,
        content_id: SERVER_CONVERSATION_CONTENT_ID,
        action: CONVERSATION_THREADS_LIST_ACTION,
        effect: "read_only",
        arguments: {
          snapshot_workspace_event_sequence:
            options.snapshotWorkspaceEventSequence ?? null,
          before_workspace_event_sequence:
            options.beforeWorkspaceEventSequence ?? null,
          before_thread_id: options.beforeThreadId ?? null,
          limit: options.limit ?? 50,
        },
      });
      return parseThreadPage(
        payload(result, CONVERSATION_THREADS_LIST_ACTION, "thread_page"),
        options,
      );
    },

    async messages(
      workspaceId: string,
      threadId: string,
      options: MessageListOptions = {},
    ): Promise<ServerConversationHistoryPage> {
      const result = await invokeConversationRead(capabilityRuntime, {
        workspace_id: workspaceId,
        content_id: SERVER_CONVERSATION_CONTENT_ID,
        action: CONVERSATION_MESSAGES_LIST_ACTION,
        effect: "read_only",
        arguments: {
          thread_id: threadId,
          before_thread_sequence: options.beforeThreadSequence ?? null,
          limit: options.limit ?? 50,
          ...(options.runCursor === undefined || options.runCursor === null
            ? {}
            : { run_cursor: options.runCursor }),
          ...(options.runRequestIds === undefined
            ? {}
            : { run_request_ids: options.runRequestIds }),
        },
      });
      const page = parseMessagePage(
        payload(result, CONVERSATION_MESSAGES_LIST_ACTION, "message_page"),
        threadId,
        options,
      );
      return {
        ...page,
        ...readFrameworkRunPageFields(result.data as Record<string, unknown>),
      };
    },

    sendMessage(
      workspaceId: string,
      input: MessageSendInput,
      lease: RemoteMutationKeyLease,
    ): Promise<ServerConversationMessageSendResult> {
      return mutation(
        capabilityRuntime,
        workspaceId,
        CONVERSATION_MESSAGE_SEND_ACTION,
        {
          target: input.target,
          reply_to_message_id: input.replyToMessageId ?? null,
          body_text: input.bodyText,
        },
        lease,
        (value) => {
          const parsed = parseSendResult(value, input.target);
          if (parsed.message.reply_to_message_id !== (input.replyToMessageId ?? null)) throw new Error("Conversation reply target changed");
          return parsed;
        },
      );
    },

    markRead(
      workspaceId: string,
      threadId: string,
      lastReadThreadSequence: number,
      lease: RemoteMutationKeyLease,
    ): Promise<ServerConversationReadResult> {
      return mutation(
        capabilityRuntime,
        workspaceId,
        CONVERSATION_READ_UPDATE_ACTION,
        {
          thread_id: threadId,
          last_read_thread_sequence: lastReadThreadSequence,
        },
        lease,
        (value) => parseReadResult(value, threadId),
      );
    },

    updatePresence(
      workspaceId: string,
      presence: ServerConversationPresenceDraft | null,
      lease: RemoteMutationKeyLease,
    ): Promise<ServerConversationPresenceUpdateResult> {
      return mutation(
        capabilityRuntime,
        workspaceId,
        CONVERSATION_PRESENCE_UPDATE_ACTION,
        { presence },
        lease,
        parsePresenceResult,
      );
    },
  };
}

export const serverConversationRuntime = createServerConversationRuntime(
  remoteCapabilityRuntime,
);

const MAX_CONVERSATION_PAGES = 100;

export async function listAllThreadMembers(
  workspaceId: string,
  threadId: string,
  runtime: ServerConversationRuntimePort,
): Promise<ServerConversationThreadMembersPage> {
  if (runtime.threadMembers === undefined)
    throw new Error("Conversation participant lists are unavailable");
  const members = new Map<
    string,
    ServerConversationThreadMembersPage["members"][number]
  >();
  let afterMemberId: string | null = null;
  let identity: Pick<
    ServerConversationThreadMembersPage,
    "kind" | "creator_member_id"
  > | null = null;
  for (let index = 0; index < MAX_CONVERSATION_PAGES; index += 1) {
    const page = await runtime.threadMembers(workspaceId, threadId, {
      afterMemberId,
      limit: 100,
    });
    if (
      page.thread_id !== threadId ||
      (identity !== null &&
        (identity.kind !== page.kind ||
          identity.creator_member_id !== page.creator_member_id))
    )
      throw new Error(
        "Conversation participant scope changed during pagination",
      );
    identity = page;
    for (const member of page.members) {
      if (
        (afterMemberId !== null && member.member_id <= afterMemberId) ||
        members.has(member.member_id)
      )
        throw new Error("Conversation participant cursor did not advance");
      members.set(member.member_id, member);
    }
    if (page.next_after_member_id === null)
      return { ...page, members: [...members.values()] };
    if (
      page.next_after_member_id === afterMemberId ||
      page.members.at(-1)?.member_id !== page.next_after_member_id
    )
      throw new Error("Conversation participant cursor did not advance");
    afterMemberId = page.next_after_member_id;
  }
  throw new Error("Conversation participants exceeded their page bound");
}

export async function listAllManagedGroups(
  workspaceId: string,
  runtime: ServerConversationRuntimePort,
): Promise<ReadonlyArray<ServerConversationGroupSummary>> {
  if (
    runtime.manageGroups === undefined ||
    runtime.supportsHostGroupManagement !== true
  )
    throw new Error(
      "Group management requires the authenticated local-host entry",
    );
  const groups = new Map<string, ServerConversationGroupSummary>();
  let afterThreadId: string | null = null;
  for (let index = 0; index < MAX_CONVERSATION_PAGES; index += 1) {
    const page = await runtime.manageGroups(workspaceId, {
      afterThreadId,
      limit: 64,
    });
    for (const group of page.groups) {
      if (
        (afterThreadId !== null && group.thread_id <= afterThreadId) ||
        groups.has(group.thread_id)
      )
        throw new Error("Conversation group cursor did not advance");
      groups.set(group.thread_id, group);
    }
    if (page.next_after_thread_id === null) return [...groups.values()];
    if (
      page.next_after_thread_id === afterThreadId ||
      page.groups.at(-1)?.thread_id !== page.next_after_thread_id
    )
      throw new Error("Conversation group cursor did not advance");
    afterThreadId = page.next_after_thread_id;
  }
  throw new Error("Conversation groups exceeded their page bound");
}

export async function listAllConversationMembers(
  workspaceId: string,
  runtime: ServerConversationRuntimePort = serverConversationRuntime,
): Promise<ReadonlyArray<ServerConversationDirectoryPage["members"][number]>> {
  return (await listAllConversationDirectory(workspaceId, runtime)).members;
}

export async function listAllConversationDirectory(
  workspaceId: string,
  runtime: ServerConversationRuntimePort = serverConversationRuntime,
): Promise<Readonly<{
  members: ReadonlyArray<ServerConversationDirectoryPage["members"][number]>;
  current_business_account_id?: string;
}>> {
  const members = new Map<
    string,
    ServerConversationDirectoryPage["members"][number]
  >();
  let afterMemberId: string | null = null;
  let currentAccountId: string | undefined;
  for (let pageIndex = 0; pageIndex < MAX_CONVERSATION_PAGES; pageIndex += 1) {
    const page = await runtime.directory(workspaceId, {
      afterMemberId,
      limit: 100,
    });
    // Only a consistent projection across this existing page walk is current.
    if (pageIndex === 0) currentAccountId = page.current_business_account_id;
    else if (currentAccountId !== page.current_business_account_id)
      currentAccountId = undefined;
    for (const member of page.members) members.set(member.member_id, member);
    if (page.next_after_member_id === null)
      return {
        members: [...members.values()],
        ...(currentAccountId === undefined
          ? {}
          : { current_business_account_id: currentAccountId }),
      };
    if (page.next_after_member_id === afterMemberId) {
      throw new Error("Server conversation directory cursor did not advance");
    }
    afterMemberId = page.next_after_member_id;
  }
  throw new Error("Server conversation directory exceeded its page bound");
}

export async function listAllConversationThreads(
  workspaceId: string,
  runtime: ServerConversationRuntimePort = serverConversationRuntime,
): Promise<ReadonlyArray<ServerConversationThreadSummary>> {
  const threads = new Map<string, ServerConversationThreadSummary>();
  let snapshot: number | null = null;
  let beforeEvent: number | null = null;
  let beforeThreadId: string | null = null;
  for (let pageIndex = 0; pageIndex < MAX_CONVERSATION_PAGES; pageIndex += 1) {
    const options: ThreadListOptions = {
      limit: 64,
      ...(snapshot === null
        ? {}
        : { snapshotWorkspaceEventSequence: snapshot }),
      ...(beforeEvent === null
        ? {}
        : { beforeWorkspaceEventSequence: beforeEvent }),
      ...(beforeThreadId === null ? {} : { beforeThreadId }),
    };
    const page = await runtime.threads(workspaceId, options);
    snapshot = page.snapshot_workspace_event_sequence;
    for (const thread of page.threads) threads.set(thread.thread_id, thread);
    if (
      page.next_before_workspace_event_sequence === null ||
      page.next_before_thread_id === null
    ) {
      return [...threads.values()];
    }
    if (
      page.next_before_workspace_event_sequence === beforeEvent &&
      page.next_before_thread_id === beforeThreadId
    ) {
      throw new Error("Server conversation thread cursor did not advance");
    }
    beforeEvent = page.next_before_workspace_event_sequence;
    beforeThreadId = page.next_before_thread_id;
  }
  throw new Error("Server conversation threads exceeded their page bound");
}
