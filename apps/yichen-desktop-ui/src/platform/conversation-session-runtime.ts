import type {
  ConversationSessionCloseRequestV1,
  ConversationSessionCreateRequestV1,
  ConversationSessionListRequestV1,
  ConversationSessionMutationReceiptV1,
  ConversationSessionPageV1,
  ConversationSessionRefV1,
  ConversationSessionRenameRequestV1,
  ConversationSessionSummaryV1,
  ConversationSessionTargetV1,
} from "../../../../.tmp/yichen-contracts/index.js";
import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";
import type { WorkspaceCapabilityRuntimePort } from "./remote-capability-runtime.js";

export type ConversationSessionRef = ConversationSessionRefV1;
export type ConversationSessionTarget = ConversationSessionTargetV1;
export type ConversationSessionSummary = ConversationSessionSummaryV1;
export type ConversationSessionListRequest = ConversationSessionListRequestV1;
export type ConversationSessionPage = ConversationSessionPageV1;
export type ConversationSessionMutation =
  | Readonly<{ kind: "create"; request: ConversationSessionCreateRequestV1 }>
  | Readonly<{ kind: "rename"; request: ConversationSessionRenameRequestV1 }>
  | Readonly<{ kind: "close"; request: ConversationSessionCloseRequestV1 }>;
export type ConversationSessionReceipt = ConversationSessionMutationReceiptV1;
export type ConversationDirectoryPort = Readonly<{
  list: (request: ConversationSessionListRequest) => Promise<ConversationSessionPage>;
  mutate: (operation: ConversationSessionMutation) => Promise<ConversationSessionReceipt>;
}>;

export const nativeConversationDirectory: ConversationDirectoryPort = {
  list: (request) => invokeDesktopCommand("beichen_conversation_session_list", "beichen.conversation_session_list", request),
  mutate: (operation) => invokeDesktopCommand(`beichen_conversation_session_${operation.kind}`, `beichen.conversation_session_${operation.kind}`, operation.request),
};

export function remoteConversationDirectory(runtime: WorkspaceCapabilityRuntimePort, workspaceId: string, kind: "framework" | "server"): ConversationDirectoryPort {
  const contentId = kind === "framework" ? "framework.beichen" : "server.conversation";
  const prefix = kind === "framework" ? "framework" : "conversation";
  const invoke = async (verb: string, args: Record<string, unknown>, mutationId?: string) => {
    const action = `${prefix}.session_${verb}`;
    const result = await runtime.invoke({ workspace_id: workspaceId, content_id: contentId, action,
      effect: mutationId === undefined ? "read_only" : "mutation", arguments: args,
      ...(mutationId === undefined ? {} : { idempotency_key: mutationId }),
    });
    if (result.content_id !== contentId || result.action !== action) throw new DesktopRuntimeError("conversation.session_invalid_response", "");
    // Server sessions wrap both pages and mutation receipts in { result }.
    // A personal projection unwraps only the outer capability, not this payload.
    if (kind === "framework") return result.data;
    const data = result.data;
    if (typeof data !== "object" || data === null || !("result" in data)
        || typeof data.result !== "object" || data.result === null || Array.isArray(data.result)) {
      throw new DesktopRuntimeError("conversation.session_invalid_response", "");
    }
    return data.result;
  };
  return {
    list: async (request) => await invoke("list", request) as ConversationSessionPage,
    mutate: async (operation) => await invoke(operation.kind, operation.request, operation.request.mutation_id) as ConversationSessionReceipt,
  };
}

export function conversationSessionMutationId(): string {
  return Array.from(globalThis.crypto.getRandomValues(new Uint8Array(16)), (byte) => byte.toString(16).padStart(2, "0")).join("");
}

export function conversationSessionKey(ref: ConversationSessionRef): string {
  return JSON.stringify([ref.authority, ref.source_workspace_id, ref.conversation_id]);
}

export function conversationTargetKey(target: ConversationSessionTarget): string {
  return target.kind === "actor" ? `actor:${target.actor_id}` : target.kind === "member" ? `member:${target.member_id}` : target.kind;
}

export function validConversationSessionTitle(title: string): boolean {
  const trimmed = title.trim();
  return trimmed !== "" && !trimmed.includes("\0") && Array.from(trimmed).length <= 128;
}

export function checkedConversationSessionReceipt(operation: ConversationSessionMutation, receipt: ConversationSessionReceipt): ConversationSessionSummary {
  const summary = receipt.session;
  if (receipt.mutation_id !== operation.request.mutation_id || !summary ||
      (operation.kind === "create" && conversationTargetKey(summary.target) !== conversationTargetKey(operation.request.target)) ||
      (operation.kind !== "create" && conversationSessionKey(summary.session) !== conversationSessionKey(operation.request.session)) ||
      (operation.kind === "close" ? summary.state !== "closed" : summary.state !== "open") ||
      (operation.kind !== "close" && summary.title !== operation.request.title.trim())) {
    throw new DesktopRuntimeError("conversation.session_result_unknown", "");
  }
  return summary;
}

export function conversationSessionResultUnknown(cause: unknown): boolean {
  if (!(cause instanceof DesktopRuntimeError)) return true;
  return !/[_.](invalid|denied|not_found|closed|revision_conflict|mutation_conflict|unsupported|source_unavailable|busy|admission_failed)$/.test(cause.code);
}

export function conversationSessionErrorText(cause: unknown): string {
  const code = cause instanceof DesktopRuntimeError ? cause.code : "";
  if (code.endsWith("revision_conflict")) return "会话已在其他位置更新，请刷新列表后重试。";
  if (code.endsWith("closed")) return "会话已关闭，不能发送新消息。";
  if (code.endsWith("not_found")) return "会话不存在或已不在此来源中。";
  if (code.endsWith("denied")) return "没有操作此会话的权限。";
  if (code.endsWith("invalid")) return "会话名称或选择不正确。";
  if (code.endsWith("mutation_conflict")) return "操作编号与原请求不一致，未替换原操作。";
  if (code.endsWith("busy")) return "会话服务正在处理其他请求，请稍后重试。";
  return "暂时无法访问会话来源。";
}
