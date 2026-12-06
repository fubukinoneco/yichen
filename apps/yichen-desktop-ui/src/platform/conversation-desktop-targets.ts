import { normalizeBrowserAddress } from "./browser-runtime.js";
import type { AttachmentPreview } from "./beichen-runtime.js";
import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";
import { checkedConversationPreview, type ConversationPreviewBytes } from "./interactive-attachment-runtime.js";
import type { InteractiveConversationRef } from "./interactive-conversation-runtime.js";
import type { NativeChatBrowserSession } from "./chat-browser-runtime.js";

export type ConversationFileAction = "copy" | "open" | "reveal";
export type NativeAttachmentTarget = Readonly<{
  kind: "native";
  id: string;
  requestId: string;
  name: string;
}>;
export type ConversationAttachmentTarget = NativeAttachmentTarget | Readonly<{ kind: "workbench"; id: string }>;

export function conversationWebAddress(value: string): string | null {
  if (!/^https?:\/\/[^/]/iu.test(value) || /[\\\s\x00-\x1f\x7f]/u.test(value)) return null;
  try {
    const address = normalizeBrowserAddress(value);
    const parsed = new URL(address);
    const host = parsed.hostname.replace(/\.+$/u, "");
    if (parsed.username !== "" || parsed.password !== "" ||
      ["ipc.localhost", "tauri.localhost", "asset.localhost"].includes(host) ||
      (host.startsWith("yichen-") && host.endsWith(".localhost"))) return null;
    return address;
  } catch { return null; }
}

function invalid(): never {
  throw new DesktopRuntimeError("conversation.desktop_target_invalid", "");
}

export async function openConversationExternalUrl(url: string): Promise<void> {
  const address = conversationWebAddress(url) ?? invalid();
  await invokeDesktopCommand("conversation_open_external_url", "conversation.open_external_url", { url: address });
}

function nativeAttachmentRequest(session: NativeChatBrowserSession, target: NativeAttachmentTarget) {
  return { session, attachment_id: target.id, request_id: target.requestId };
}

export async function readNativeAttachment(session: NativeChatBrowserSession, target: NativeAttachmentTarget): Promise<ConversationPreviewBytes> {
  const result = await invokeDesktopCommand<ReturnType<typeof nativeAttachmentRequest>, { bytes_base64: unknown; truncated: unknown }>(
    "beichen_conversation_attachment_read_text", "beichen.conversation_attachment_read_text", nativeAttachmentRequest(session, target),
  );
  return checkedConversationPreview(result.bytes_base64, result.truncated);
}

export function openNativeMessageAttachmentPreview(
  session: NativeChatBrowserSession, target: NativeAttachmentTarget, invoke = invokeDesktopCommand,
): Promise<AttachmentPreview> {
  return invoke(
    "beichen_conversation_message_preview_open", "beichen.conversation_message_preview_open", nativeAttachmentRequest(session, target),
  );
}

export async function actOnNativeAttachment(session: NativeChatBrowserSession, target: NativeAttachmentTarget, action: ConversationFileAction): Promise<void> {
  await invokeDesktopCommand("beichen_conversation_attachment_desktop", "beichen.conversation_attachment_desktop",
    { ...nativeAttachmentRequest(session, target), action });
}

export async function actOnWorkbenchAttachment(scope: InteractiveConversationRef, attachmentId: string, action: ConversationFileAction): Promise<void> {
  await invokeDesktopCommand("conversation_framework_attachment_desktop", "conversation.framework.attachment.desktop",
    { ...scope, attachment_id: attachmentId, action });
}
