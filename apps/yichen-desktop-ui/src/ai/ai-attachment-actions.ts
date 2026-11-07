import type {
  AiConversationAttachment,
  AiFloatingAction,
} from "./ai-floating-state.js";

export type AiAttachmentCommandPort = Readonly<{
  discardAttachment: (attachmentId: string) => Promise<void>;
  saveAttachmentAs: (attachmentId: string) => Promise<unknown>;
}>;

export async function discardPendingAiAttachment(
  port: Pick<AiAttachmentCommandPort, "discardAttachment">,
  attachment: AiConversationAttachment,
): Promise<AiFloatingAction> {
  try {
    if (attachment.temporary) await port.discardAttachment(attachment.attachmentId);
    return {
      type: "ai.attachment_removed",
      attachmentId: attachment.attachmentId,
    };
  } catch {
    return {
      type: "ai.attachment_discard_failed",
      code: "beichen.attachment_discard_failed",
    };
  }
}

export async function saveReceivedAiAttachment(
  port: Pick<AiAttachmentCommandPort, "saveAttachmentAs">,
  attachment: AiConversationAttachment,
): Promise<AiFloatingAction | null> {
  if (!attachment.capabilities.includes("save_as")) return null;
  try {
    await port.saveAttachmentAs(attachment.attachmentId);
    return null;
  } catch {
    return {
      type: "ai.attachment_save_failed",
      code: "beichen.attachment_save_failed",
    };
  }
}
