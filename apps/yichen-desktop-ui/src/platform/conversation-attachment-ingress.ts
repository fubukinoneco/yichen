import { isTauri } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { DesktopRuntimeError } from "./ipc-client.js";

const imageTypes = new Set(["image/png", "image/jpeg", "image/webp", "image/gif"]);
export const LOCAL_CLIPBOARD_IMAGE_LIMIT = 10 * 1024 * 1024;
export const CONVERSATION_CLIPBOARD_IMAGE_COMMAND = "conversation.clipboard_image.prepare";
export const CONVERSATION_CLIPBOARD_IMAGE_INVOKE = "conversation_clipboard_image_prepare";

export function clipboardImageFromPaste(event: ClipboardEvent): File | null {
  const data = event.clipboardData;
  if (!event.isTrusted || data === null) return null;
  const file = Array.from(data.files).find((item) => imageTypes.has(item.type));
  if (file !== undefined) return file;
  for (const item of Array.from(data.items)) {
    if (item.kind === "file" && imageTypes.has(item.type)) {
      const image = item.getAsFile();
      if (image !== null && imageTypes.has(image.type)) return image;
    }
  }
  return null;
}

export async function encodeConversationClipboardImage(image: File, maxBytes: number) {
  if (image.size === 0 || !imageTypes.has(image.type)) {
    throw new DesktopRuntimeError("conversation.clipboard_image_invalid", "");
  }
  if (image.size > maxBytes) throw new DesktopRuntimeError("beichen.attachment_too_large", "");
  const bytes = new Uint8Array(await image.arrayBuffer());
  if (bytes.length !== image.size) throw new DesktopRuntimeError("conversation.clipboard_image_invalid", "");
  const chunks: string[] = [];
  for (let offset = 0; offset < bytes.length; offset += 0x8000) {
    chunks.push(String.fromCharCode(...bytes.subarray(offset, offset + 0x8000)));
  }
  return { mime_type: image.type, bytes_base64: btoa(chunks.join("")) };
}

export type ConversationNativeDrop = Readonly<{ drop_ref: string; x: number; y: number }>;

export async function listenForConversationFileDrops(listener: (drop: ConversationNativeDrop) => void): Promise<() => void> {
  if (!isTauri()) return () => undefined;
  return listen<ConversationNativeDrop>("yichen://conversation-file-drop", ({ payload }) => {
    if (payload !== null && typeof payload === "object" && /^[0-9a-f]{32}$/u.test(payload.drop_ref) &&
      Number.isFinite(payload.x) && Number.isFinite(payload.y)) listener(payload);
  }, { target: { kind: "Webview", label: "main" } });
}
