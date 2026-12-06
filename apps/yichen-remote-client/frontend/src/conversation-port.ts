import type { ServerConversationRuntimePort } from "../../../yichen-desktop-ui/src/platform/server-conversation-runtime.js";
import type { ServerConversationDirectoryPage, ServerConversationMessagePage, ServerConversationMessageSendResult,
  ServerConversationReadResult, ServerConversationThreadPage, WorkspaceRemoteCapabilityInvokeResult } from "../../../../.tmp/yichen-contracts/index.js";
import { native, type Selection, type ConversationRead, type ConversationMutation } from "./native.js";
import { nativeResultField } from "./native-result.js";

export type ConversationPort = Pick<ServerConversationRuntimePort, "directory" | "threads" | "messages" | "sendMessage" | "markRead">;
export interface ConversationNativePort {
  conversationRead(selection: Selection, read: ConversationRead): Promise<WorkspaceRemoteCapabilityInvokeResult>;
  conversationMutate(selection: Selection, mutation: ConversationMutation): Promise<WorkspaceRemoteCapabilityInvokeResult>;
}

function field<T>(result: WorkspaceRemoteCapabilityInvokeResult, action: string, name: string): T {
  return nativeResultField(result, "server.conversation", action, name);
}

export function createConversationPort(selected: Selection, broker: ConversationNativePort = native): ConversationPort {
  const selection = Object.freeze({ ...selected });
  function workspace(workspaceId: string) { if (workspaceId !== selection.workspace_id) throw "remote.request_context_changed"; }
  return Object.freeze({
    async directory(workspaceId, options = {}) {
      workspace(workspaceId); if (options.limit !== undefined && options.limit !== 100) throw "client.conversation_arguments_invalid";
      return field<ServerConversationDirectoryPage>(await broker.conversationRead(selection, { kind: "directory", after_member_id: options.afterMemberId ?? null }), "conversation.directory", "directory");
    },
    async threads(workspaceId, options = {}) {
      workspace(workspaceId); if (options.limit !== undefined && options.limit !== 50) throw "client.conversation_arguments_invalid";
      const continued = options.beforeThreadId != null || options.beforeWorkspaceEventSequence != null || options.snapshotWorkspaceEventSequence != null;
      if (continued && (options.beforeThreadId == null || options.beforeWorkspaceEventSequence == null || options.snapshotWorkspaceEventSequence == null)) throw "client.conversation_arguments_invalid";
      const cursor = continued ? { snapshot_workspace_event_sequence: options.snapshotWorkspaceEventSequence!, before_workspace_event_sequence: options.beforeWorkspaceEventSequence!, before_thread_id: options.beforeThreadId! } : null;
      return field<ServerConversationThreadPage>(await broker.conversationRead(selection, { kind: "threads", cursor }), "conversation.threads_list", "thread_page");
    },
    async messages(workspaceId, threadId, options = {}) {
      workspace(workspaceId);
      if (options.runCursor != null || options.runRequestIds !== undefined || (options.limit !== undefined && options.limit !== 50)) throw "client.conversation_arguments_invalid";
      return field<ServerConversationMessagePage>(await broker.conversationRead(selection, { kind: "messages", thread_id: threadId, before_thread_sequence: options.beforeThreadSequence ?? null }), "conversation.messages_list", "message_page");
    },
    async sendMessage(workspaceId, input, lease) {
      workspace(workspaceId);
      const arguments_ = { target: input.target, reply_to_message_id: input.replyToMessageId ?? null, body_text: input.bodyText };
      const mutationId = lease.keyFor(JSON.stringify({ workspaceId, action: "conversation.message_send", ...arguments_ }));
      const result = field<ServerConversationMessageSendResult>(await broker.conversationMutate(selection, { kind: "send", mutation_id: mutationId, ...arguments_ }), "conversation.message_send", "result");
      lease.clear(); return result;
    },
    async markRead(workspaceId, threadId, lastReadThreadSequence, lease) {
      workspace(workspaceId);
      const arguments_ = { thread_id: threadId, last_read_thread_sequence: lastReadThreadSequence };
      const mutationId = lease.keyFor(JSON.stringify({ workspaceId, action: "conversation.read_update", ...arguments_ }));
      const result = field<ServerConversationReadResult>(await broker.conversationMutate(selection, { kind: "read", mutation_id: mutationId, ...arguments_ }), "conversation.read_update", "result");
      lease.clear(); return result;
    },
  } satisfies ConversationPort);
}
