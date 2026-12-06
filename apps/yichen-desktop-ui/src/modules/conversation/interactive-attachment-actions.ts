import { conversationSessionMutationId } from "../../platform/conversation-session-runtime.js";
import { INTERACTIVE_ATTACHMENT_LIMIT, type InteractiveAttachmentRuntime, type InteractiveAttachmentSelectionSource } from "../../platform/interactive-attachment-runtime.js";
import type { InteractiveConversationRef } from "../../platform/interactive-conversation-runtime.js";
import { interactiveErrorCode, interactiveMutationUnconfirmed, type AttachmentCommand, type InteractiveAttachmentDraft, type InteractiveSessionState } from "./interactive-session-state.js";

export function interactiveAttachmentActions(runtime: InteractiveAttachmentRuntime, scope: InteractiveConversationRef,
  state: InteractiveSessionState, allowed: boolean) {
  const update = (id: string, change: (current: InteractiveAttachmentDraft) => InteractiveAttachmentDraft) => {
    state.update((draft) => draft.attachments.operationId !== id ? draft : { ...draft, attachments: change(draft.attachments) });
  };
  const owns = (id: string) => state.read().attachments.operationId === id;
  function begin(id: string, phase: "selecting" | "mutating", reconciliation = false) {
    const { attachments, pending } = state.read();
    if (!allowed || pending !== null || attachments.operationId !== null || (attachments.pending !== null) !== reconciliation) return false;
    state.update((draft) => ({ ...draft, attachments: { ...draft.attachments, phase, operationId: id, error: null } }));
    return true;
  }
  const finish = (id: string) => update(id, (current) => ({ ...current, phase: "idle", operationId: null }));

  async function mutate(id: string, command: AttachmentCommand): Promise<boolean> {
    if (!owns(id)) return false;
    try {
      if (command.action === "add") {
        const attachment = await runtime.add(command.request);
        update(id, (current) => {
          const known = new Map(current.known).set(attachment.id, attachment);
          while (known.size > 256) {
            const oldest = known.keys().next().value;
            if (oldest === undefined) break;
            known.delete(oldest);
          }
          return { ...current, items: [...current.items.filter((item) => item.id !== attachment.id), attachment],
            known, pending: null, revision: current.revision + 1 };
        });
      } else {
        await runtime.remove(command.request);
        update(id, (current) => {
          const known = new Map(current.known);
          known.delete(command.request.attachment_id);
          return { ...current, items: current.items.filter((item) => item.id !== command.request.attachment_id),
            previewId: current.previewId === command.request.attachment_id ? null : current.previewId,
            known, pending: null, revision: current.revision + 1 };
        });
      }
      return true;
    } catch (cause) {
      const code = interactiveErrorCode(cause);
      const unknown = interactiveMutationUnconfirmed(cause) &&
        !["conversation.attachment_unavailable", "conversation.attachment_removed"].includes(code);
      update(id, (current) => ({ ...current, pending: unknown ? command : null, error: unknown
        ? "附件操作结果未确认，请核对原操作。"
        : `附件操作未接纳（${code}）。` }));
      return false;
    }
  }

  return {
    async choose(source?: InteractiveAttachmentSelectionSource) {
      const limit = INTERACTIVE_ATTACHMENT_LIMIT - state.read().attachments.items.length;
      const id = conversationSessionMutationId();
      if (limit < 1 || !begin(id, "selecting")) return;
      try {
        const selection = await runtime.select({ ...scope, request_id: id, limit }, source);
        if (!owns(id) || selection.status === "cancelled") return;
        update(id, (current) => ({ ...current, phase: "mutating" }));
        for (const item of selection.items) {
          if (!await mutate(id, { action: "add", request: { ...scope, request_id: conversationSessionMutationId(), selection_ref: item.selection_ref } })) break;
        }
      } catch (cause) {
        const code = interactiveErrorCode(cause);
        const error = code === "beichen.attachment_too_large" && source?.kind === "clipboard"
          ? "粘贴图片不能超过 10 MB。" : code === "conversation.framework.attachment_selection_limit"
            ? `还可添加 ${limit} 个附件。` : code === "conversation.framework.attachment_selection_busy"
              ? "附件选择窗口仍打开，请关闭后重试。" : code === "conversation.framework.attachment_selection_timed_out"
                ? "选择附件超时，本次未添加。请关闭选择窗口后重试。" : `未能选择附件（${code}）。`;
        update(id, (current) => ({ ...current, error }));
      } finally { finish(id); }
    },
    async remove(attachmentId: string) {
      const id = conversationSessionMutationId();
      if (!state.read().attachments.items.some((item) => item.id === attachmentId) || !begin(id, "mutating")) return;
      try { await mutate(id, { action: "remove", request: { ...scope, request_id: id, attachment_id: attachmentId } }); }
      finally { finish(id); }
    },
    async reconcile() {
      const command = state.read().attachments.pending;
      if (command === null) return;
      const id = command.request.request_id;
      if (!begin(id, "mutating", true)) return;
      try { await mutate(id, command); }
      finally { finish(id); }
    },
  };
}
