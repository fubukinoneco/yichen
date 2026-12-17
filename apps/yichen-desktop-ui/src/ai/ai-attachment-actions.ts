import type {
  AiConversationAttachment,
  AiFloatingAction,
  AiFloatingState,
} from "./ai-floating-state.js";

export type AiAttachmentCommandPort = Readonly<{
  discardAttachment: (attachmentId: string) => Promise<void>;
  saveAttachmentAs: (attachmentId: string) => Promise<unknown>;
}>;

// Serialize only the draft ownership handoff, not the lifetime of a Run.
export function createAiDraftAttachmentMutations(onChange: (locked: ReadonlySet<string>) => void) {
  const owners = new Map<string, symbol>();
  const publish = () => onChange(new Set(owners.keys()));
  return {
    isLocked: (scope: string) => owners.has(scope),
    claim(scope: string): (() => void) | null {
      if (owners.has(scope)) return null;
      const owner = Symbol();
      owners.set(scope, owner);
      publish();
      return () => {
        if (owners.get(scope) !== owner) return;
        owners.delete(scope);
        publish();
      };
    },
  };
}

export function findAiDraftAttachment(
  state: AiFloatingState,
  target: AiConversationAttachment,
): AiConversationAttachment | undefined {
  return state.pendingAttachments.find((attachment) =>
    attachment.attachmentId === target.attachmentId && attachment.transferId === target.transferId);
}

export function canRemoveAiDraftAttachment(state: AiFloatingState, attachment: AiConversationAttachment): boolean {
  // A failed send can restore a receipt without proving that native rejected it.
  const requestInFlight = state.activeRequestId !== null || state.pendingRequestIds.length > 0;
  return !state.stagingAttachments && findAiDraftAttachment(state, attachment) !== undefined &&
    !(requestInFlight && state.restoredAttachmentIds.includes(attachment.attachmentId));
}

export async function discardOwnedAiDraftAttachment(
  port: Pick<AiAttachmentCommandPort, "discardAttachment">,
  state: AiFloatingState,
  target: AiConversationAttachment,
): Promise<AiFloatingAction | null> {
  const attachment = findAiDraftAttachment(state, target);
  if (attachment === undefined || !canRemoveAiDraftAttachment(state, attachment)) return null;
  // A late terminal/history receipt can prove ownership even after UI restoration.
  const referenced = state.messages.some((message) =>
    message.attachments.some((item) => item.attachmentId === attachment.attachmentId) ||
    message.blocks.some((block) => block.kind === "attachment" && block.attachment.attachmentId === attachment.attachmentId));
  return referenced
    ? { type: "ai.attachment_removed", attachmentId: attachment.attachmentId }
    : discardPendingAiAttachment(port, attachment);
}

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
