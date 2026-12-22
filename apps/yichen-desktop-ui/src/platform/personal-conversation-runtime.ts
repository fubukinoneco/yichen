import type {
  ConversationLivePollResult,
  WorkspaceRemoteCapabilityInvokeRequest,
  WorkspaceRemoteCapabilityInvokeResult,
} from "../../../../.tmp/yichen-contracts/index.js";
import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";
import type { ConversationDirectoryPort, ConversationSessionPage, ConversationSessionReceipt } from "./conversation-session-runtime.js";
import type {
  RemoteCapabilityCommandInvoker,
  RemoteWorkspaceConnectionState,
} from "./remote-capability-runtime.js";
import { parsePersonalRoster } from "./workspace-roster-runtime.js";
import { parsePersonalConversationLivePoll } from "./conversation-live-runtime.js";
import type { ConversationDisplayCache, ConversationDisplayCacheEntry } from "./conversation-history-window.js";
import { readConversationResponsePart, type ConversationResponsePart } from "./conversation-response-part.js";
import {
  conversationFileLegacyBody,
  type ConversationFileAttachmentV1,
  type ConversationFileMetadataPageV1,
  type ConversationFilesCapabilitiesV1,
} from "./conversation-media-runtime.js";
import {
  readConversationContent,
  readConversationContentMessage,
  readConversationContentCapabilities,
  canonicalConversationJson,
  conversationContentLegacyBody,
  type ConversationContentCapabilitiesV1,
  type ConversationContentV1,
} from "./conversation-content.js";

export function personalConversationError(
  cause: unknown,
  operation: "read" | "receipt" | "mutation" = "mutation",
): string {
  const code = cause instanceof DesktopRuntimeError ? cause.code : "";
  if (code === "conversation.personal.pending_limit")
    return "未确认操作已达上限，请先检查原操作回执。";
  if (code === "conversation.personal.mutation_conflict")
    return "原操作编号与内容不一致，原未决记录已保留。";
  if (code === "conversation.personal.context_changed")
    return "工作区连接已变化，请重新打开此工作区；原未决操作仍保留。";
  if (code.startsWith("identity.") || code === "remote.request_context_changed")
    return "当前身份已变化，请重新打开此工作区。";
  if (code === "conversation.personal.pending_version_unsupported")
    return "本机未决操作版本较新，当前版本无法读取。";
  if (code === "conversation.personal.reply_unsupported")
    return "此工作区尚不支持回复原消息，内容已保留。";
  if (code === "conversation.target_offline")
    return "对方的北辰中枢（AI）当前不在线，消息未发送；内容已保留。";
  if (code === "conversation.files_target_unsupported")
    return "与北辰中枢（AI）私聊时暂不支持普通附件，内容已保留。";
  if (code === "interconnect.runtime_stopped" && operation !== "mutation")
    return "共享对话服务已停止。";
  if (operation === "read") return "暂时无法读取共享对话。";
  if (operation === "receipt") return "暂时无法核对共享对话回执。";
  return "共享对话暂不可用，未确认的原操作仍保留。";
}

export type PersonalConversationAuthor = Readonly<{
  actor_id: string;
  actor_kind: "human" | "ai";
  display_name: string;
  source_device_id: string;
  source_workspace_id: string;
  avatar_data_url: string | null;
}>;
type PersonalConversationReply = Readonly<{ reply_to_message_id?: string }>;
type PersonalConversationWrite = PersonalConversationReply & Readonly<{
  conversation_id: string;
  mutation_id: string;
}>;

export type PersonalConversationMessage = PersonalConversationReply & Partial<ConversationResponsePart> & Readonly<{
  message_id: string;
  mutation_id?: string;
  conversation_id: string;
  body: string;
  content?: ConversationContentV1;
  files?: readonly ConversationFileAttachmentV1[];
  created_at_ms: number;
  author: PersonalConversationAuthor;
}>;
export type PersonalConversationContact = Readonly<{
  actor_id: string;
  actor_kind: "ai";
  display_name: string;
  source_device_id: string;
  source_workspace_id: string;
  conversation_id: string;
  profile_revision: string;
}>;
export type PersonalConversationDirectory = Readonly<{
  public_conversation_id: string;
  directory_revision: string;
  contacts: readonly PersonalConversationContact[];
  next_cursor: string | null;
}>;
export type PersonalConversationHistory = Readonly<{
  messages: readonly PersonalConversationMessage[];
  next_cursor: string | null;
}>;
export type PersonalConversationPresentationCapabilitiesV1 = Readonly<{
  version: 1;
  reply_to_message_id: true;
  message_parts: true;
}>;
export type PersonalConversationProfile = Readonly<{
  actor_id: string;
  source_device_id: string;
  source_workspace_id: string;
  revision: string;
  not_modified?: boolean;
  display_name?: string;
  avatar_data_url: string | null;
}>;
export type PersonalConversationReceipt =
  | Readonly<{
      status: "published";
      mutation_id: string;
      message: PersonalConversationMessage;
    }>
  | Readonly<{ status: "not_found"; mutation_id: string }>;
export type PersonalConversationIntent = Readonly<{
  request: PersonalConversationWrite & Readonly<{
    body: string;
    author: PersonalConversationAuthor;
  }>;
  created_at_ms: number;
}>;
export type PersonalConversationContentIntent = Readonly<{
  request: Readonly<{
    version: 1;
    request: PersonalConversationIntent["request"];
    content: ConversationContentV1;
  }>;
  request_fingerprint: string;
  created_at_ms: number;
  created_with_binding?: string;
}>;
export type PersonalConversationContentReceipt =
  | Readonly<{ version: 1; status: "published"; mutation_id: string; request_fingerprint: string; message: PersonalConversationMessage & Readonly<{ content: ConversationContentV1 }> }>
  | Readonly<{ version: 1; status: "not_found"; mutation_id: string; request_fingerprint: string }>;
export type PersonalConversationFileIntent = Readonly<{
  request: Readonly<{
    version: 1;
    request: PersonalConversationIntent["request"];
    files: readonly ConversationFileAttachmentV1[];
  }>;
  request_fingerprint: string;
  created_at_ms: number;
  created_with_binding?: string;
}>;
export type PersonalConversationFileReceipt =
  | Readonly<{ version: 1; status: "published"; mutation_id: string; request_fingerprint: string; message: PersonalConversationMessage; files: readonly ConversationFileAttachmentV1[] }>
  | Readonly<{ version: 1; status: "not_found"; mutation_id: string; request_fingerprint: string }>;

export type PersonalConversationContext = Readonly<{
  workspace_id: string;
  binding_fence: string;
  native_author: PersonalConversationAuthor;
  can_manage_groups: boolean;
}>;
export type PersonalConversationParticipantRef = Readonly<{
  actor_id: string;
  actor_kind: "human" | "ai";
  source_device_id: string;
  source_workspace_id: string;
}>;
export type PersonalConversationParticipant = Readonly<{
  participant: PersonalConversationParticipantRef;
  display_name: string | null;
  accepting: boolean | null;
}>;
export type PersonalConversationParticipantsPage = Readonly<{
  participants: readonly PersonalConversationParticipant[];
  directory_revision: string;
  next_cursor: string | null;
}>;
export type PersonalConversationGroup = Readonly<{
  conversation_id: string;
  display_name: string;
  creator: PersonalConversationParticipantRef;
  member_count: number;
  created_at_ms: number;
}>;
export type PersonalConversationGroupsPage = Readonly<{
  groups: readonly PersonalConversationGroup[];
  directory_revision: string;
  next_cursor: string | null;
}>;
export type PersonalConversationGroupMembersPage = Readonly<{
  conversation_id: string;
  creator: PersonalConversationParticipantRef;
  participants: readonly PersonalConversationParticipant[];
  next_cursor: string | null;
}>;
export type PersonalConversationGroupCreate = Readonly<{
  mutation_id: string;
  display_name: string;
  participants: readonly PersonalConversationParticipantRef[];
}>;
export type PersonalConversationGroupDissolve = Readonly<{
  mutation_id: string;
  conversation_id: string;
}>;
export type PersonalConversationGroupReceipt =
  | Readonly<{
      status: "created";
      mutation_id: string;
      group: PersonalConversationGroup;
    }>
  | Readonly<{
      status: "dissolved";
      mutation_id: string;
      conversation_id: string;
      dissolved_at_ms: number;
    }>
  | Readonly<{ status: "not_found"; mutation_id: string }>;
export type PersonalConversationGroupOperation =
  | Readonly<{
      kind: "group_create";
      request: PersonalConversationGroupCreate;
      author: PersonalConversationAuthor;
    }>
  | Readonly<{
      kind: "group_dissolve" | "manage_group_dissolve";
      request: PersonalConversationGroupDissolve;
      author: PersonalConversationAuthor;
    }>;
export type PersonalConversationGroupIntent = Readonly<{
  operation: PersonalConversationGroupOperation;
  created_at_ms: number;
  created_with_binding?: string;
}>;

export interface PersonalConversationRuntimePort {
  sessionDirectory?(workspaceId: string): ConversationDirectoryPort;
  fileCapabilities?(workspaceId: string): Promise<ConversationFilesCapabilitiesV1 | null>;
  fileMetadata?(workspaceId: string, conversationId: string, messageIds: readonly string[]): Promise<ConversationFileMetadataPageV1>;
  filePending?(workspaceId: string): Promise<readonly PersonalConversationFileIntent[]>;
  fileReceipt?(workspaceId: string, mutationId: string, requestFingerprint: string): Promise<PersonalConversationFileReceipt>;
  publishFiles?(workspaceId: string, intent: PersonalConversationWrite & Readonly<{ text: string; files: readonly ConversationFileAttachmentV1[] }>): Promise<PersonalConversationFileReceipt>;
  readDisplayCache?(workspaceId: string, conversationId: string): Promise<ConversationDisplayCache<PersonalConversationMessage>>;
  listDisplayCache?(workspaceId: string): Promise<readonly ConversationDisplayCacheEntry[]>;
  writeDisplayCache?(workspaceId: string, conversationId: string, expectedBinding: string, messages: readonly PersonalConversationMessage[], displayTitle: string, conversationKind: ConversationDisplayCacheEntry["conversation_kind"]): Promise<void>;
  contentCapabilities?(workspaceId: string): Promise<ConversationContentCapabilitiesV1 | null>;
  contentHistory?(workspaceId: string, conversationId: string, cursor?: string | null): Promise<PersonalConversationHistory>;
  presentationCapabilities?(workspaceId: string): Promise<PersonalConversationPresentationCapabilitiesV1 | null>;
  presentationHistory?(workspaceId: string, conversationId: string, cursor?: string | null): Promise<PersonalConversationHistory>;
  contentPending?(workspaceId: string): Promise<readonly PersonalConversationContentIntent[]>;
  contentReceipt?(workspaceId: string, mutationId: string, requestFingerprint: string): Promise<PersonalConversationContentReceipt>;
  publishContent?(workspaceId: string, intent: PersonalConversationWrite & Readonly<{ content: ConversationContentV1 }>): Promise<PersonalConversationContentReceipt>;
  readonly connectionState?: RemoteWorkspaceConnectionState;
  livePoll?(
    workspaceId: string,
    conversationId: string,
    epoch: string,
  ): Promise<ConversationLivePollResult>;
  roster?(
    workspaceId: string,
  ): Promise<
    import("../../../../.tmp/yichen-contracts/index.js").PdiPersonalRosterV1
  >;
  context(workspaceId: string): Promise<PersonalConversationContext>;
  author(workspaceId: string): Promise<PersonalConversationAuthor>;
  directory(
    workspaceId: string,
    cursor?: string | null,
  ): Promise<PersonalConversationDirectory>;
  history(
    workspaceId: string,
    conversationId: string,
    cursor?: string | null,
  ): Promise<PersonalConversationHistory>;
  profile(
    workspaceId: string,
    contact: PersonalConversationContact,
    revision?: string,
  ): Promise<PersonalConversationProfile>;
  pending(workspaceId: string): Promise<readonly PersonalConversationIntent[]>;
  receipt(
    workspaceId: string,
    mutationId: string,
  ): Promise<PersonalConversationReceipt>;
  publish(
    workspaceId: string,
    intent: PersonalConversationWrite & Readonly<{ body: string }>,
  ): Promise<PersonalConversationReceipt>;
  participants(
    workspaceId: string,
    cursor?: string | null,
  ): Promise<PersonalConversationParticipantsPage>;
  groups(
    workspaceId: string,
    cursor?: string | null,
  ): Promise<PersonalConversationGroupsPage>;
  groupMembers(
    workspaceId: string,
    conversationId: string,
    cursor?: string | null,
  ): Promise<PersonalConversationGroupMembersPage>;
  createGroup(
    workspaceId: string,
    input: PersonalConversationGroupCreate,
  ): Promise<PersonalConversationGroupReceipt>;
  dissolveGroup(
    workspaceId: string,
    input: PersonalConversationGroupDissolve,
  ): Promise<PersonalConversationGroupReceipt>;
  groupReceipt(
    workspaceId: string,
    mutationId: string,
  ): Promise<PersonalConversationGroupReceipt>;
  manageGroups(
    workspaceId: string,
    cursor?: string | null,
  ): Promise<PersonalConversationGroupsPage>;
  manageDissolveGroup(
    workspaceId: string,
    input: PersonalConversationGroupDissolve,
  ): Promise<PersonalConversationGroupReceipt>;
  pendingGroups(
    workspaceId: string,
  ): Promise<readonly PersonalConversationGroupIntent[]>;
}

function invalid(): never {
  throw new DesktopRuntimeError(
    "conversation.personal.result_invalid",
    "personal-conversation",
  );
}
function object(value: unknown): Record<string, unknown> {
  if (value === null || typeof value !== "object" || Array.isArray(value))
    invalid();
  return value as Record<string, unknown>;
}
function text(value: unknown, max = 512): string {
  if (typeof value !== "string" || value.length === 0 || value.length > max)
    invalid();
  return value;
}
function hex(value: unknown, length: number): string {
  const result = text(value, length);
  if (result.length !== length || !/^[0-9a-f]+$/.test(result)) invalid();
  return result;
}
function replyField(value: unknown): PersonalConversationReply {
  if (value === undefined || value === null) return {};
  const reply_to_message_id = hex(value, 32);
  if (/^0+$/.test(reply_to_message_id)) invalid();
  return { reply_to_message_id };
}
function timestamp(value: unknown): number {
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 1)
    invalid();
  return value;
}
function avatar(value: unknown): string | null {
  if (value === undefined || value === null) return null;
  const result = text(value, 43_720);
  if (!/^data:image\/(png|jpeg|webp);base64,[A-Za-z0-9+/]+=*$/.test(result))
    invalid();
  return result;
}
function cursor(value: unknown): string | null {
  return value === undefined || value === null ? null : text(value, 512);
}
function author(value: unknown): PersonalConversationAuthor {
  const result = object(value);
  if (result.actor_kind !== "human" && result.actor_kind !== "ai") invalid();
  return {
    actor_id: hex(result.actor_id, result.actor_kind === "human" ? 64 : 32),
    actor_kind: result.actor_kind,
    display_name: text(result.display_name, 128),
    source_device_id: hex(result.source_device_id, 32),
    source_workspace_id: text(result.source_workspace_id),
    avatar_data_url: avatar(result.avatar_data_url),
  };
}
function message(value: unknown): PersonalConversationMessage {
  const result = object(value);
  const messageId = hex(result.message_id, 32);
  const reply = replyField(result.reply_to_message_id);
  if (messageId === reply.reply_to_message_id) invalid();
  return {
    message_id: messageId,
    ...reply,
    ...(result.mutation_id === undefined
      ? {}
      : { mutation_id: text(result.mutation_id, 256) }),
    conversation_id: hex(result.conversation_id, 32),
    body: text(result.body, 4_000),
    ...(result.content === undefined ? {} : {
      content: readConversationContent(result.content, text(result.body, 4_000)),
    }),
    created_at_ms: timestamp(result.created_at_ms),
    author: author(result.author),
  };
}
function presentationPart(message: PersonalConversationMessage, parts: unknown): ConversationResponsePart | undefined {
  if (message.author.actor_kind !== "ai" || parts === null || typeof parts !== "object" || Array.isArray(parts) ||
    !Object.hasOwn(parts, message.message_id)) return undefined;
  return readConversationResponsePart((parts as Record<string, unknown>)[message.message_id]);
}

function contentHistoryPage(value: unknown, conversationId: string, presentation = false): PersonalConversationHistory {
  const result = object(value);
  if (result.version !== 1 || !Array.isArray(result.messages) || result.messages.length > 40) invalid();
  const messages = result.messages.map((row) => {
    const parsed = readConversationContentMessage(row, message, (entry) => entry.body);
    if (parsed.conversation_id !== conversationId) invalid();
    const part = presentation ? presentationPart(parsed, result.message_parts) : undefined;
    return part === undefined ? parsed : { ...parsed, ...part };
  });
  if (new Set(messages.map((entry) => entry.message_id)).size !== messages.length) invalid();
  return { messages, next_cursor: cursor(result.next_cursor) };
}
function receipt(
  value: unknown,
  mutationId: string,
): PersonalConversationReceipt {
  const result = object(value);
  if (result.mutation_id !== mutationId) invalid();
  if (result.status === "published") {
    const published = message(result.message);
    if (published.mutation_id !== mutationId) invalid();
    return { status: "published", mutation_id: mutationId, message: published };
  }
  if (result.status !== "not_found") invalid();
  return { status: "not_found", mutation_id: mutationId };
}
function contentReceipt(value: unknown, mutationId: string, fingerprint?: string): PersonalConversationContentReceipt {
  const result = object(value);
  if (result.version !== 1 || result.mutation_id !== mutationId) invalid();
  const requestFingerprint = hex(result.request_fingerprint, 64);
  if (fingerprint !== undefined && requestFingerprint !== fingerprint) invalid();
  const common = { version: 1 as const, mutation_id: mutationId, request_fingerprint: requestFingerprint };
  if (result.status === "not_found") return {...common,status:"not_found"};
  if (result.status !== "published") invalid();
  const published = readConversationContentMessage(result.message, message, (entry) => entry.body);
  if (published.mutation_id !== mutationId) invalid();
  return {...common,status:"published",message:published};
}
function fileReceipt(value: unknown, mutationId: string, fingerprint?: string): PersonalConversationFileReceipt {
  const result = object(value);
  if (result.version !== 1 || result.mutation_id !== mutationId) invalid();
  const requestFingerprint = hex(result.request_fingerprint, 64);
  if (fingerprint !== undefined && requestFingerprint !== fingerprint) invalid();
  const common = { version: 1 as const, mutation_id: mutationId, request_fingerprint: requestFingerprint };
  if (result.status === "not_found") return { ...common, status: "not_found" };
  if (result.status !== "published" || !Array.isArray(result.files) || result.files.length < 1 || result.files.length > 4) invalid();
  const files = result.files as ConversationFileAttachmentV1[];
  const published = message(result.message);
  if (published.mutation_id !== mutationId) invalid();
  return { ...common, status: "published", files, message: { ...published, files } };
}
function contact(value: unknown): PersonalConversationContact {
  const result = object(value);
  if (result.actor_kind !== "ai") invalid();
  return {
    actor_id: hex(result.actor_id, 32),
    actor_kind: "ai",
    display_name: text(result.display_name, 128),
    source_device_id: hex(result.source_device_id, 32),
    source_workspace_id: text(result.source_workspace_id),
    conversation_id: hex(result.conversation_id, 32),
    profile_revision: text(result.profile_revision, 256),
  };
}

function participantRef(value: unknown): PersonalConversationParticipantRef {
  const result = object(value);
  if (result.actor_kind !== "human" && result.actor_kind !== "ai") invalid();
  return {
    actor_id: hex(result.actor_id, result.actor_kind === "human" ? 64 : 32),
    actor_kind: result.actor_kind,
    source_device_id: hex(result.source_device_id, 32),
    source_workspace_id: text(result.source_workspace_id),
  };
}
function participant(value: unknown): PersonalConversationParticipant {
  const result = object(value);
  const ref = participantRef(result.participant);
  if (
    ref.actor_kind === "human"
      ? result.accepting !== null
      : typeof result.accepting !== "boolean"
  )
    invalid();
  return {
    participant: ref,
    display_name:
      result.display_name === null ? null : text(result.display_name, 128),
    accepting: result.accepting as boolean | null,
  };
}
function group(value: unknown): PersonalConversationGroup {
  const result = object(value);
  if (
    typeof result.member_count !== "number" ||
    !Number.isSafeInteger(result.member_count) ||
    result.member_count < 1 ||
    result.member_count > 100
  )
    invalid();
  const creator = participantRef(result.creator);
  if (creator.actor_kind !== "human") invalid();
  return {
    conversation_id: hex(result.conversation_id, 32),
    display_name: text(result.display_name, 128),
    creator,
    member_count: result.member_count,
    created_at_ms: timestamp(result.created_at_ms),
  };
}
function groupReceipt(
  value: unknown,
  mutationId: string,
): PersonalConversationGroupReceipt {
  const result = object(value);
  if (result.mutation_id !== mutationId) invalid();
  if (result.status === "created")
    return {
      status: "created",
      mutation_id: mutationId,
      group: group(result.group),
    };
  if (result.status === "dissolved")
    return {
      status: "dissolved",
      mutation_id: mutationId,
      conversation_id: hex(result.conversation_id, 32),
      dissolved_at_ms: timestamp(result.dissolved_at_ms),
    };
  if (result.status !== "not_found") invalid();
  return { status: "not_found", mutation_id: mutationId };
}

export function personalParticipantKey(
  ref: PersonalConversationParticipantRef,
): string {
  return JSON.stringify([
    ref.actor_kind,
    ref.actor_id,
    ref.source_device_id,
    ref.source_workspace_id,
  ]);
}

export function createPersonalConversationRuntime(
  invokeCommand: RemoteCapabilityCommandInvoker = invokeDesktopCommand,
  connectionState?: RemoteWorkspaceConnectionState,
): PersonalConversationRuntimePort {
  const contexts = new Map<string, Promise<PersonalConversationContext>>();
  const contentDiscovery = new Map<string, Promise<ConversationContentCapabilitiesV1 | null>>();
  const presentationDiscovery = new Map<string, Promise<PersonalConversationPresentationCapabilitiesV1 | null>>();
  const fileDiscovery = new Map<string, Promise<ConversationFilesCapabilitiesV1 | null>>();
  const rawInvoke = async (
    workspaceId: string,
    action: string,
    arguments_: Record<string, unknown>,
    mutationId?: string,
  ) => {
    const result = await invokeCommand<
      WorkspaceRemoteCapabilityInvokeRequest,
      WorkspaceRemoteCapabilityInvokeResult
    >("personal_conversation_invoke", "conversation.personal.invoke", {
      workspace_id: workspaceId,
      content_id: "conversation.personal",
      action,
      effect: mutationId === undefined ? "read_only" : "mutation",
      ...(mutationId === undefined ? {} : { idempotency_key: mutationId }),
      arguments: arguments_,
    });
    if (
      result.content_id !== "conversation.personal" ||
      result.action !== action
    )
      invalid();
    return result.data;
  };
  const context = (
    workspaceId: string,
  ): Promise<PersonalConversationContext> => {
    const existing = contexts.get(workspaceId);
    if (existing !== undefined) return existing;
    const pending = rawInvoke(workspaceId, "personal.context", {}).then(
      (value) => {
        const result = object(value);
        const nativeAuthor = author(result.native_author);
        if (
          result.workspace_id !== workspaceId ||
          nativeAuthor.actor_kind !== "human" ||
          typeof result.can_manage_groups !== "boolean" ||
          (result.can_manage_groups &&
            nativeAuthor.source_workspace_id !== workspaceId)
        )
          invalid();
        return {
          workspace_id: workspaceId,
          binding_fence: hex(result.binding_fence, 64),
          native_author: nativeAuthor,
          can_manage_groups: result.can_manage_groups,
        };
      },
    ).catch((cause) => {
      // Only an unsuccessful capture can be retried. Never replace a bound fence.
      if (contexts.get(workspaceId) === pending) contexts.delete(workspaceId);
      throw cause;
    });
    contexts.set(workspaceId, pending);
    return pending;
  };
  const invoke = async (
    workspaceId: string,
    action: string,
    args: Record<string, unknown>,
    mutationId?: string,
  ) => {
    const captured = await context(workspaceId);
    return rawInvoke(
      workspaceId,
      action,
      { ...args, expected_binding: captured.binding_fence },
      mutationId,
    );
  };
  const readGroups = async (
    workspaceId: string,
    action: string,
    before?: string | null,
  ): Promise<PersonalConversationGroupsPage> => {
    const result = object(
      await invoke(workspaceId, action, { cursor: before ?? null, limit: 40 }),
    );
    if (!Array.isArray(result.groups) || result.groups.length > 40) invalid();
    return {
      groups: result.groups.map(group),
      directory_revision: text(result.directory_revision, 256),
      next_cursor: cursor(result.next_cursor),
    };
  };
  const dissolve = async (
    workspaceId: string,
    input: PersonalConversationGroupDissolve,
    action: string,
  ) => {
    const result = groupReceipt(
      await invoke(
        workspaceId,
        action,
        {
          mutation_id: input.mutation_id,
          conversation_id: input.conversation_id,
        },
        input.mutation_id,
      ),
      input.mutation_id,
    );
    if (
      result.status === "created" ||
      (result.status === "dissolved" &&
        result.conversation_id !== input.conversation_id)
    )
      invalid();
    return result;
  };
  const contentCapabilities = (workspaceId: string): Promise<ConversationContentCapabilitiesV1 | null> => {
    const existing=contentDiscovery.get(workspaceId);
    if (existing !== undefined) return existing;
    const pending=invoke(workspaceId,"pdi.content_capabilities",{}).then(readConversationContentCapabilities).catch((cause) => {
      if (cause instanceof DesktopRuntimeError && cause.code === "remote.unsupported_operation") return null;
      contentDiscovery.delete(workspaceId);throw cause;
    });
    contentDiscovery.set(workspaceId,pending);
    return pending;
  };
  const fileCapabilities = (workspaceId: string): Promise<ConversationFilesCapabilitiesV1 | null> => {
    const existing = fileDiscovery.get(workspaceId);
    if (existing !== undefined) return existing;
    const pending = invoke(workspaceId, "pdi.file_capabilities_v1", {}).then((value) => {
      const result = object(value);
      if (result.version !== 1 || result.capability !== "conversation.files.v1" ||
        result.max_file_bytes !== 32 * 1024 * 1024 || result.max_files !== 4) invalid();
      return result as unknown as ConversationFilesCapabilitiesV1;
    }).catch((cause) => {
      if (cause instanceof DesktopRuntimeError && ["remote.unsupported_operation", "remote.capability_operation_unsupported"].includes(cause.code)) return null;
      fileDiscovery.delete(workspaceId);
      throw cause;
    });
    fileDiscovery.set(workspaceId, pending);
    return pending;
  };
  const presentationCapabilities = (workspaceId: string): Promise<PersonalConversationPresentationCapabilitiesV1 | null> => {
    const existing = presentationDiscovery.get(workspaceId);
    if (existing !== undefined) return existing;
    const pending = invoke(workspaceId, "pdi.presentation_capabilities_v1", {}).then((value) => {
      const result = object(value);
      if (result.version !== 1 || result.reply_to_message_id !== true || result.message_parts !== true) invalid();
      return { version: 1, reply_to_message_id: true, message_parts: true } as const;
    }).catch((cause) => {
      if (cause instanceof DesktopRuntimeError && ["remote.unsupported_operation", "remote.capability_operation_unsupported",
        "conversation.personal.operation_denied"].includes(cause.code)) return null;
      presentationDiscovery.delete(workspaceId);
      throw cause;
    });
    presentationDiscovery.set(workspaceId, pending);
    return pending;
  };
  return Object.freeze({
    ...(connectionState === undefined ? {} : { connectionState }),
    context,
    sessionDirectory(workspaceId: string): ConversationDirectoryPort {
      return {
        list: async (request) => await invoke(workspaceId, "pdi.session_list", request) as ConversationSessionPage,
        mutate: async (operation) => await invoke(workspaceId, `pdi.session_${operation.kind}`, operation.request, operation.request.mutation_id) as ConversationSessionReceipt,
      };
    },
    contentCapabilities,
    fileCapabilities,
    presentationCapabilities,
    async presentationHistory(workspaceId: string, conversationId: string, before?: string | null) {
      return contentHistoryPage(await invoke(workspaceId, "pdi.presentation_history_v1", {
        conversation_id: conversationId, cursor: before ?? null, limit: 40,
      }), conversationId, true);
    },
    async fileMetadata(workspaceId: string, conversationId: string, messageIds: readonly string[]) {
      const result = await invoke(workspaceId, "pdi.file_metadata_v1", {
        conversation_id: conversationId, message_ids: messageIds,
      }) as ConversationFileMetadataPageV1;
      if (result.version !== 1 || result.conversation_id !== conversationId || !Array.isArray(result.messages)) invalid();
      return result;
    },
    async listDisplayCache(workspaceId: string) {
      const result = await invokeCommand<
        Readonly<{ source_kind: "personal"; workspace_id: string }>,
        Readonly<{ version: 1; conversations: readonly ConversationDisplayCacheEntry[] }>
      >("remote_human_display_cache_list", "remote_human.display_cache_list", { source_kind: "personal", workspace_id: workspaceId });
      return result.conversations;
    },
    async readDisplayCache(workspaceId: string, conversationId: string) {
      const result = await invokeCommand<
        Readonly<{ source_kind: "personal"; workspace_id: string; conversation_id: string }>,
        ConversationDisplayCache<unknown>
      >("remote_human_display_cache_read", "remote_human.display_cache_read", {
        source_kind: "personal", workspace_id: workspaceId, conversation_id: conversationId,
      });
      const messages = result.messages.map((raw) => {
        const entry = message(raw);
        const row = raw as PersonalConversationMessage;
        return { ...entry, ...(entry.author.actor_kind === "ai" ? readConversationResponsePart(row) : undefined),
          ...(row.files === undefined ? {} : { files: row.files }) };
      });
      if (result.version !== 1 || messages.some((entry) => entry.conversation_id !== conversationId)) invalid();
      return { ...result, messages };
    },
    async writeDisplayCache(workspaceId: string, conversationId: string, expectedBinding: string, messages: readonly PersonalConversationMessage[], displayTitle: string, conversationKind: ConversationDisplayCacheEntry["conversation_kind"]) {
      await invokeCommand("remote_human_display_cache_write", "remote_human.display_cache_write", {
        source_kind: "personal", workspace_id: workspaceId, conversation_id: conversationId,
        expected_binding: expectedBinding, messages, display_title: displayTitle, conversation_kind: conversationKind,
      });
    },
    async filePending(workspaceId: string) {
      const captured = await context(workspaceId);
      const result = object(await invoke(workspaceId, "personal.pending", {}));
      if (result.file_intents === undefined) return [];
      if (!Array.isArray(result.file_intents) || result.file_intents.length > 8) invalid();
      return result.file_intents.map((value): PersonalConversationFileIntent => {
        const entry = object(value);
        const envelope = object(entry.request);
        const original = object(envelope.request);
        const nativeAuthor = author(original.author);
        if (envelope.version !== 1 || !Array.isArray(envelope.files) ||
          nativeAuthor.actor_kind !== "human" || personalParticipantKey(nativeAuthor) !== personalParticipantKey(captured.native_author)) invalid();
        return {
          request: { version: 1, request: {
            conversation_id: hex(original.conversation_id, 32), mutation_id: hex(original.mutation_id, 32),
            body: text(original.body, 4_000), author: nativeAuthor, ...replyField(original.reply_to_message_id),
          }, files: envelope.files as ConversationFileAttachmentV1[] },
          request_fingerprint: hex(entry.request_fingerprint, 64), created_at_ms: timestamp(entry.created_at_ms),
          ...(entry.created_with_binding === undefined ? {} : { created_with_binding: hex(entry.created_with_binding, 64) }),
        };
      });
    },
    async fileReceipt(workspaceId: string, mutationId: string, requestFingerprint: string) {
      return fileReceipt(await invoke(workspaceId, "pdi.file_receipt_v1", {
        mutation_id: mutationId, request_fingerprint: requestFingerprint,
      }), mutationId, requestFingerprint);
    },
    async publishFiles(workspaceId: string, intent: PersonalConversationWrite & Readonly<{ text: string; files: readonly ConversationFileAttachmentV1[] }>) {
      const result = fileReceipt(await invoke(workspaceId, "pdi.file_publish_v1", {
        conversation_id: intent.conversation_id, mutation_id: intent.mutation_id, text: intent.text, files: intent.files,
        ...replyField(intent.reply_to_message_id),
      }, intent.mutation_id), intent.mutation_id);
      if (result.status === "published" && (result.message.conversation_id !== intent.conversation_id ||
        result.message.body !== conversationFileLegacyBody(intent.text, intent.files) ||
        result.message.reply_to_message_id !== intent.reply_to_message_id ||
        canonicalConversationJson(result.files) !== canonicalConversationJson(intent.files))) invalid();
      return result;
    },
    async contentHistory(workspaceId: string, conversationId: string, before?: string | null) {
      return contentHistoryPage(await invoke(workspaceId, "pdi.content_history_v1", {
        conversation_id:conversationId,cursor:before ?? null,limit:40,
      }), conversationId);
    },
    async contentPending(workspaceId: string) {
      const captured = await context(workspaceId);
      const result = object(await invoke(workspaceId,"personal.pending",{}));
      if (result.content_intents === undefined) return [];
      if (!Array.isArray(result.content_intents) || result.content_intents.length > 8) invalid();
      return result.content_intents.map((value): PersonalConversationContentIntent => {
        const entry=object(value);const envelope=object(entry.request);const original=object(envelope.request);
        const nativeAuthor=author(original.author);
        if (envelope.version !== 1 || nativeAuthor.actor_kind !== "human" ||
          personalParticipantKey(nativeAuthor) !== personalParticipantKey(captured.native_author)) invalid();
        const body=text(original.body,4_000);
        const content=readConversationContent(envelope.content,body);
        return {
          request:{version:1,request:{conversation_id:hex(original.conversation_id,32),mutation_id:hex(original.mutation_id,32),
            body,author:nativeAuthor,...replyField(original.reply_to_message_id)},content},
          request_fingerprint:hex(entry.request_fingerprint,64),created_at_ms:timestamp(entry.created_at_ms),
          ...(entry.created_with_binding === undefined ? {} : {created_with_binding:hex(entry.created_with_binding,64)}),
        };
      });
    },
    async contentReceipt(workspaceId: string, mutationId: string, requestFingerprint: string) {
      return contentReceipt(await invoke(workspaceId,"pdi.content_receipt_v1",{mutation_id:mutationId,request_fingerprint:requestFingerprint}),mutationId,requestFingerprint);
    },
    async publishContent(workspaceId: string, intent: PersonalConversationWrite & Readonly<{ content: ConversationContentV1 }>) {
      readConversationContent(intent.content);
      const result=contentReceipt(await invoke(workspaceId,"pdi.content_publish_v1",{
        conversation_id:intent.conversation_id,mutation_id:intent.mutation_id,content:intent.content,...replyField(intent.reply_to_message_id),
      },intent.mutation_id),intent.mutation_id);
      if (result.status === "published" && (result.message.conversation_id !== intent.conversation_id ||
        result.message.reply_to_message_id !== intent.reply_to_message_id ||
        canonicalConversationJson(result.message.content) !== canonicalConversationJson(intent.content))) invalid();
      return result;
    },
    async livePoll(workspaceId: string, conversationId: string, epoch: string) {
      return parsePersonalConversationLivePoll(
        await invoke(workspaceId, "pdi.live_poll", {
          conversation_id: conversationId,
          epoch,
        }),
        workspaceId,
        conversationId,
        epoch,
      );
    },
    async roster(workspaceId: string) {
      return parsePersonalRoster(
        await invoke(workspaceId, "personal.roster", {}),
        workspaceId,
      );
    },
    async author(workspaceId: string) {
      return (await context(workspaceId)).native_author;
    },
    async directory(workspaceId: string, before?: string | null) {
      const result = object(
        await invoke(workspaceId, "pdi.directory", {
          cursor: before ?? null,
          limit: 40,
        }),
      );
      if (!Array.isArray(result.contacts) || result.contacts.length > 40)
        invalid();
      return {
        public_conversation_id: hex(result.public_conversation_id, 32),
        directory_revision: text(result.directory_revision, 256),
        contacts: result.contacts.map(contact),
        next_cursor: cursor(result.next_cursor),
      };
    },
    async history(
      workspaceId: string,
      conversationId: string,
      before?: string | null,
    ) {
      const result = object(
        await invoke(workspaceId, "pdi.history", {
          conversation_id: conversationId,
          cursor: before ?? null,
          limit: 40,
        }),
      );
      if (!Array.isArray(result.messages) || result.messages.length > 40)
        invalid();
      const messages = result.messages.map(message);
      if (messages.some((entry) => entry.conversation_id !== conversationId))
        invalid();
      return { messages, next_cursor: cursor(result.next_cursor) };
    },
    async profile(
      workspaceId: string,
      source: PersonalConversationContact,
      revision?: string,
    ) {
      const result = object(
        await invoke(workspaceId, "pdi.profile", {
          actor_id: source.actor_id,
          source_device_id: source.source_device_id,
          source_workspace_id: source.source_workspace_id,
          revision: revision ?? null,
        }),
      );
      if (
        result.actor_id !== source.actor_id ||
        result.source_device_id !== source.source_device_id ||
        result.source_workspace_id !== source.source_workspace_id ||
        (result.not_modified !== undefined && result.not_modified !== true) ||
        (result.not_modified === true &&
          (revision === undefined || result.revision !== revision))
      )
        invalid();
      return {
        actor_id: source.actor_id,
        source_device_id: source.source_device_id,
        source_workspace_id: source.source_workspace_id,
        revision: text(result.revision, 256),
        ...(result.not_modified === true
          ? { not_modified: true }
          : { display_name: text(result.display_name, 128) }),
        avatar_data_url: avatar(result.avatar_data_url),
      };
    },
    async pending(workspaceId: string) {
      const captured = await context(workspaceId);
      const result = object(await invoke(workspaceId, "personal.pending", {}));
      if (!Array.isArray(result.intents) || result.intents.length > 8)
        invalid();
      return result.intents.map((value) => {
        const entry = object(value);
        const request = object(entry.request);
        const nativeAuthor = author(request.author);
        if (
          nativeAuthor.actor_kind !== "human" ||
          personalParticipantKey(nativeAuthor) !==
            personalParticipantKey(captured.native_author)
        )
          invalid();
        return {
          request: {
            conversation_id: hex(request.conversation_id, 32),
            mutation_id: hex(request.mutation_id, 32),
            body: text(request.body, 4_000),
            author: nativeAuthor,
            ...replyField(request.reply_to_message_id),
          },
          created_at_ms: timestamp(entry.created_at_ms),
        };
      });
    },
    async receipt(workspaceId: string, mutationId: string) {
      return receipt(
        await invoke(workspaceId, "pdi.receipt", { mutation_id: mutationId }),
        mutationId,
      );
    },
    async publish(
      workspaceId: string,
      intent: PersonalConversationWrite & Readonly<{ body: string }>,
    ) {
      // Deliberately omit browser-supplied authorship, including on retry.
      const result = receipt(
        await invoke(
          workspaceId,
          "pdi.publish",
          {
            conversation_id: intent.conversation_id,
            mutation_id: intent.mutation_id,
            body: intent.body,
            ...replyField(intent.reply_to_message_id),
          },
          intent.mutation_id,
        ),
        intent.mutation_id,
      );
      if (
        result.status === "published" &&
        (result.message.conversation_id !== intent.conversation_id ||
          result.message.body !== intent.body || result.message.reply_to_message_id !== intent.reply_to_message_id)
      )
        invalid();
      return result;
    },
    async participants(workspaceId: string, before?: string | null) {
      const result = object(
        await invoke(workspaceId, "pdi.participants", {
          cursor: before ?? null,
          limit: 40,
        }),
      );
      if (
        !Array.isArray(result.participants) ||
        result.participants.length > 40
      )
        invalid();
      return {
        participants: result.participants.map(participant),
        directory_revision: text(result.directory_revision, 256),
        next_cursor: cursor(result.next_cursor),
      };
    },
    groups: (workspaceId: string, before?: string | null) =>
      readGroups(workspaceId, "pdi.groups", before),
    manageGroups: (workspaceId: string, before?: string | null) =>
      readGroups(workspaceId, "personal.manage_groups", before),
    async groupMembers(
      workspaceId: string,
      conversationId: string,
      before?: string | null,
    ) {
      const result = object(
        await invoke(workspaceId, "pdi.group_members", {
          conversation_id: conversationId,
          cursor: before ?? null,
          limit: 40,
        }),
      );
      if (
        result.conversation_id !== conversationId ||
        !Array.isArray(result.participants) ||
        result.participants.length > 40
      )
        invalid();
      return {
        conversation_id: conversationId,
        creator: participantRef(result.creator),
        participants: result.participants.map(participant),
        next_cursor: cursor(result.next_cursor),
      };
    },
    async createGroup(
      workspaceId: string,
      input: PersonalConversationGroupCreate,
    ) {
      const result = groupReceipt(
        await invoke(
          workspaceId,
          "pdi.group_create",
          {
            mutation_id: input.mutation_id,
            display_name: input.display_name.trim(),
            participants: input.participants.map((entry) => ({
              actor_id: entry.actor_id,
              actor_kind: entry.actor_kind,
              source_device_id: entry.source_device_id,
              source_workspace_id: entry.source_workspace_id,
            })),
          },
          input.mutation_id,
        ),
        input.mutation_id,
      );
      if (
        result.status === "dissolved" ||
        (result.status === "created" &&
          (result.group.display_name !== input.display_name.trim() ||
            result.group.member_count !== input.participants.length + 1))
      )
        invalid();
      return result;
    },
    dissolveGroup: (
      workspaceId: string,
      input: PersonalConversationGroupDissolve,
    ) => dissolve(workspaceId, input, "pdi.group_dissolve"),
    manageDissolveGroup: (
      workspaceId: string,
      input: PersonalConversationGroupDissolve,
    ) => dissolve(workspaceId, input, "personal.manage_group_dissolve"),
    async groupReceipt(workspaceId: string, mutationId: string) {
      return groupReceipt(
        await invoke(workspaceId, "pdi.group_receipt", {
          mutation_id: mutationId,
        }),
        mutationId,
      );
    },
    async pendingGroups(workspaceId: string) {
      const captured = await context(workspaceId);
      const result = object(await invoke(workspaceId, "personal.pending", {}));
      if (
        !Array.isArray(result.group_intents) ||
        result.group_intents.length > 8
      )
        invalid();
      return result.group_intents.map(
        (raw): PersonalConversationGroupIntent => {
          const entry = object(raw);
          const operation = object(entry.operation);
          const nativeAuthor = author(operation.author);
          if (
            personalParticipantKey(nativeAuthor) !==
            personalParticipantKey(captured.native_author)
          )
            invalid();
          const request = object(operation.request);
          const mutationId = hex(request.mutation_id, 32);
          let parsed: PersonalConversationGroupOperation;
          if (operation.kind === "group_create") {
            if (
              !Array.isArray(request.participants) ||
              request.participants.length < 1 ||
              request.participants.length > 99
            )
              invalid();
            parsed = {
              kind: "group_create",
              author: nativeAuthor,
              request: {
                mutation_id: mutationId,
                display_name: text(request.display_name, 128),
                participants: request.participants.map(participantRef),
              },
            };
          } else {
            if (
              operation.kind !== "group_dissolve" &&
              operation.kind !== "manage_group_dissolve"
            )
              invalid();
            parsed = {
              kind: operation.kind,
              author: nativeAuthor,
              request: {
                mutation_id: mutationId,
                conversation_id: hex(request.conversation_id, 32),
              },
            };
          }
          return {
            operation: parsed,
            created_at_ms: timestamp(entry.created_at_ms),
            ...(entry.created_with_binding === undefined
              ? {}
              : { created_with_binding: hex(entry.created_with_binding, 64) }),
          };
        },
      );
    },
  });
}

/** Reconnection only checks source-bound receipts; mutations need an explicit click. */
export async function reconcilePersonalGroupPending(
  runtime: PersonalConversationRuntimePort,
  workspaceId: string,
) {
  const pending = await runtime.pendingGroups(workspaceId);
  const results = await Promise.all(
    pending.map(async (intent) => {
      try {
        const receipt = await runtime.groupReceipt(
          workspaceId,
          intent.operation.request.mutation_id,
        );
        const operation = intent.operation;
        if (
          operation.kind === "group_create" &&
          receipt.status === "created" &&
          receipt.group.display_name === operation.request.display_name &&
          receipt.group.member_count ===
            operation.request.participants.length + 1 &&
          personalParticipantKey(receipt.group.creator) ===
            personalParticipantKey(operation.author)
        )
          return null;
        if (
          operation.kind !== "group_create" &&
          receipt.status === "dissolved" &&
          receipt.conversation_id === operation.request.conversation_id
        )
          return null;
      } catch {
        // Unknown/conflicting proof leaves the original operation and payload intact.
      }
      return intent;
    }),
  );
  return results.filter(
    (entry): entry is PersonalConversationGroupIntent => entry !== null,
  );
}

export type PersonalPendingResolution = Readonly<{
  unresolved: readonly PersonalConversationIntent[];
  published: readonly PersonalConversationMessage[];
}>;

export async function reconcilePersonalContentPending(
  runtime: PersonalConversationRuntimePort,
  workspaceId: string,
): Promise<Readonly<{unresolved: readonly PersonalConversationContentIntent[];published: readonly PersonalConversationMessage[]}>> {
  if (runtime.contentPending === undefined || runtime.contentReceipt === undefined) return {unresolved:[],published:[]};
  const pending=await runtime.contentPending(workspaceId);
  const results=await Promise.all(pending.map(async (intent) => {
    try {
      const result=await runtime.contentReceipt!(workspaceId,intent.request.request.mutation_id,intent.request_fingerprint);
      if (result.status === "published" &&
        result.message.conversation_id === intent.request.request.conversation_id &&
        result.message.reply_to_message_id === intent.request.request.reply_to_message_id &&
        result.message.body === conversationContentLegacyBody(intent.request.content) &&
        canonicalConversationJson(result.message.content) === canonicalConversationJson(intent.request.content) &&
        personalAuthorsMatch(result.message.author,intent.request.request.author)) return {intent,published:result.message};
    } catch {
      // Unknown never publishes or replaces the frozen original intent.
    }
    return {intent,published:null};
  }));
  return {
    unresolved:results.filter((result) => result.published === null).map((result) => result.intent),
    published:results.flatMap((result) => result.published === null ? [] : [result.published]),
  };
}

export async function reconcilePersonalFilePending(
  runtime: PersonalConversationRuntimePort,
  workspaceId: string,
): Promise<Readonly<{ unresolved: readonly PersonalConversationFileIntent[]; published: readonly PersonalConversationMessage[] }>> {
  if (runtime.filePending === undefined || runtime.fileReceipt === undefined) return { unresolved: [], published: [] };
  const pending = await runtime.filePending(workspaceId);
  const results = await Promise.all(pending.map(async (intent) => {
    const original = intent.request.request;
    try {
      const result = await runtime.fileReceipt!(workspaceId, original.mutation_id, intent.request_fingerprint);
      if (result.status === "published" && result.message.conversation_id === original.conversation_id &&
        result.message.reply_to_message_id === original.reply_to_message_id &&
        result.message.body === original.body && personalAuthorsMatch(result.message.author, original.author) &&
        canonicalConversationJson(result.files) === canonicalConversationJson(intent.request.files)) {
        return { intent, published: result.message };
      }
    } catch {
      // Unknown keeps the original descriptor and exact receipt key. No publish here.
    }
    return { intent, published: null };
  }));
  return {
    unresolved: results.filter((result) => result.published === null).map((result) => result.intent),
    published: results.flatMap((result) => result.published === null ? [] : [result.published]),
  };
}

/** Mount, refresh and reconnection reconcile receipts only. Never publishes. */
export async function reconcilePersonalPending(
  runtime: PersonalConversationRuntimePort,
  workspaceId: string,
): Promise<PersonalPendingResolution> {
  const pending = await runtime.pending(workspaceId);
  const results = await Promise.all(
    pending.map(async (intent) => {
      try {
        const result = await runtime.receipt(
          workspaceId,
          intent.request.mutation_id,
        );
        if (
          result.status === "published" &&
          result.message.conversation_id === intent.request.conversation_id &&
          result.message.reply_to_message_id === intent.request.reply_to_message_id &&
          result.message.body === intent.request.body &&
          personalAuthorsMatch(result.message.author, intent.request.author)
        ) {
          return { intent, published: result.message };
        }
      } catch {
        // No receipt evidence means the persisted original intent stays pending.
      }
      return { intent, published: null };
    }),
  );
  return {
    unresolved: results
      .filter((result) => result.published === null)
      .map((result) => result.intent),
    published: results.flatMap((result) =>
      result.published === null ? [] : [result.published],
    ),
  };
}

function personalAuthorsMatch(
  left: PersonalConversationAuthor,
  right: PersonalConversationAuthor,
): boolean {
  return (
    left.actor_id === right.actor_id &&
    left.actor_kind === right.actor_kind &&
    left.display_name === right.display_name &&
    left.source_device_id === right.source_device_id &&
    left.source_workspace_id === right.source_workspace_id &&
    left.avatar_data_url === right.avatar_data_url
  );
}

export function mergePersonalMessages(
  current: readonly PersonalConversationMessage[],
  next: readonly PersonalConversationMessage[],
  conversationId: string,
  direction: "latest" | "earlier" = "latest",
): Readonly<{ messages: readonly PersonalConversationMessage[]; overflow: boolean }> {
  const currentRows = [...new Map(current
    .filter((entry) => entry.conversation_id === conversationId)
    .map((entry) => [entry.message_id, entry])).values()];
  const incomingRows = [...new Map(next
    .filter((entry) => entry.conversation_id === conversationId)
    .map((entry) => [entry.message_id, entry])).values()];
  const incomingIds = new Set(incomingRows.map((entry) => entry.message_id));
  const firstOverlap = currentRows.findIndex((entry) => incomingIds.has(entry.message_id));
  let merged: PersonalConversationMessage[];
  if (firstOverlap === -1) {
    merged = direction === "earlier" ? [...incomingRows, ...currentRows] : [...currentRows, ...incomingRows];
  } else {
    // Pages already carry thread order. Shared IDs anchor overlapping ranges,
    // including parts published at the same timestamp or an older cached order.
    merged = currentRows.slice(0, firstOverlap);
    const positions = new Map(currentRows.map((entry, index) => [entry.message_id, index]));
    let cursor = firstOverlap;
    for (const entry of incomingRows) {
      const position = positions.get(entry.message_id);
      if (position !== undefined && position >= cursor) {
        while (cursor <= position) {
          const retained = currentRows[cursor++];
          if (retained !== undefined && !incomingIds.has(retained.message_id)) merged.push(retained);
        }
      }
      merged.push(entry);
    }
    for (const retained of currentRows.slice(cursor)) {
      if (!incomingIds.has(retained.message_id)) merged.push(retained);
    }
  }
  return { messages: direction === "earlier" ? merged.slice(0, 400) : merged.slice(-400), overflow: merged.length > 400 };
}

export type PersonalConversationMessageWindow = Readonly<{
  messages: readonly PersonalConversationMessage[];
  olderCursor: string | null;
  needsPageBoundary: boolean;
}>;

export function mergePersonalMessageWindow(
  current: PersonalConversationMessageWindow,
  incoming: readonly PersonalConversationMessage[],
  conversationId: string,
  direction: "latest" | "earlier" = "latest",
  authority?: Readonly<{
    messages: readonly PersonalConversationMessage[];
    latestPage: PersonalConversationHistory;
    oldestPage: PersonalConversationHistory;
  }>,
  replace = false,
  browsingEarlier = false,
): PersonalConversationMessageWindow {
  if (direction === "latest" && browsingEarlier && !replace) return current;
  const merged = mergePersonalMessages(current.messages, incoming, conversationId, direction);
  if (authority !== undefined && direction === "earlier") {
    return { messages: merged.messages, olderCursor: authority.oldestPage.next_cursor, needsPageBoundary: false };
  }
  const needsPageBoundary = current.needsPageBoundary || merged.overflow;
  if (authority !== undefined && (replace || needsPageBoundary)) {
    // Personal cursors are opaque. Never attach a page cursor to an arbitrary
    // cropped row; fall back to a complete, bounded authoritative window.
    const page = authority.messages.length <= 400
      ? { messages: authority.messages, next_cursor: authority.oldestPage.next_cursor }
      : authority.latestPage;
    return { messages: page.messages, olderCursor: page.next_cursor, needsPageBoundary: false };
  }
  return { messages: merged.messages, olderCursor: needsPageBoundary ? null : current.olderCursor, needsPageBoundary };
}
