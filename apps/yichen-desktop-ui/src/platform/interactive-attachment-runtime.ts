import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";
import { encodeConversationClipboardImage, LOCAL_CLIPBOARD_IMAGE_LIMIT } from "./conversation-attachment-ingress.js";
import type { InteractiveConversationRef } from "./interactive-conversation-runtime.js";

export const INTERACTIVE_ATTACHMENT_LIMIT = 4;
export const CONVERSATION_PREVIEW_BYTE_LIMIT = 64 * 1024;
const visualPreviewLimit = 10 * 1024 * 1024;
const visualChunkSize = 1024 * 1024;
export type InteractiveAttachment = Readonly<{ id: string; name: string; size: number; kind: "copy" | "reference" }>;
type SelectedItem = Readonly<{ selection_ref: string; name: string; size: number }>;
type Selection = Readonly<{ request_id: string; status: "selected" | "cancelled"; items: readonly SelectedItem[] }>;
type Page = Readonly<{ attachments: readonly InteractiveAttachment[]; nextCursor: string | null }>;
type Removal = Readonly<{ request_id: string; attachment_id: string; removed: true }>;
export type ConversationPreviewBytes = Readonly<{ bytes: Uint8Array<ArrayBuffer>; truncated: boolean }>;
type Mutation = InteractiveConversationRef & Readonly<{ request_id: string }>;

export type InteractiveAttachmentSelectionSource =
  | Readonly<{ kind: "drop"; drop_ref: string }>
  | Readonly<{ kind: "clipboard"; image: File }>;

export type InteractiveAttachmentRuntime = Readonly<{
  select: (request: Mutation & Readonly<{ limit: number }>, source?: InteractiveAttachmentSelectionSource) => Promise<Selection>;
  add: (request: Mutation & Readonly<{ selection_ref: string }>) => Promise<InteractiveAttachment>;
  list: (scope: InteractiveConversationRef, cursor?: string | null, limit?: number) => Promise<Page>;
  remove: (request: Mutation & Readonly<{ attachment_id: string }>) => Promise<Removal>;
  preview: (scope: InteractiveConversationRef, attachmentId: string) => Promise<ConversationPreviewBytes>;
  previewVisual?: (scope: InteractiveConversationRef, attachmentId: string, signal: AbortSignal) => Promise<ConversationPreviewBytes>;
}>;
type Invoke = <Request>(name: string, operation: string, payload: Request) => Promise<unknown>;

function object(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function interactiveAttachmentId(value: unknown): value is string {
  return typeof value === "string" && /^[0-9a-f]{32}$/u.test(value);
}

export function interactiveAttachmentIds(value: unknown): value is string[] {
  return Array.isArray(value) && value.length <= INTERACTIVE_ATTACHMENT_LIMIT &&
    Array.from(value).every(interactiveAttachmentId) && new Set(value).size === value.length;
}

function validName(value: unknown): value is string {
  return typeof value === "string" && value.trim() !== "" && value.length <= 512 && !/[\\/\x00-\x1f\x7f]/u.test(value);
}

function size(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

function unconfirmed(): never {
  throw new DesktopRuntimeError("conversation.attachment_response_unconfirmed", "");
}

function readAttachment(value: unknown): InteractiveAttachment {
  if (!object(value) || !interactiveAttachmentId(value.id) || !validName(value.name) || !size(value.size) ||
    (value.kind !== "copy" && value.kind !== "reference")) return unconfirmed();
  return { id: value.id, name: value.name, size: value.size, kind: value.kind };
}

function readSelected(value: unknown): SelectedItem {
  if (!object(value) || !interactiveAttachmentId(value.selection_ref) || !validName(value.name) || !size(value.size)) return unconfirmed();
  return { selection_ref: value.selection_ref, name: value.name, size: value.size };
}

function decodePreviewBytes(value: unknown, limit: number): Uint8Array<ArrayBuffer> {
  if (typeof value !== "string" || value.length % 4 !== 0 ||
    value.length > Math.ceil(limit / 3) * 4 || !/^[A-Za-z0-9+/]*={0,2}$/u.test(value)) return unconfirmed();
  let decoded: string;
  try { decoded = atob(value); } catch { return unconfirmed(); }
  if (decoded.length > limit) return unconfirmed();
  const bytes = new Uint8Array(decoded.length);
  for (let i = 0; i < bytes.length; i++) bytes[i] = decoded.charCodeAt(i);
  return bytes;
}

export function checkedConversationPreview(value: unknown, truncated: unknown): ConversationPreviewBytes {
  if (typeof truncated !== "boolean") return unconfirmed();
  const bytes = decodePreviewBytes(value, CONVERSATION_PREVIEW_BYTE_LIMIT);
  if (truncated && bytes.length !== CONVERSATION_PREVIEW_BYTE_LIMIT) return unconfirmed();
  return { bytes, truncated };
}

export function createInteractiveAttachmentRuntime(invoke: Invoke): InteractiveAttachmentRuntime {
  const command = (verb: "select" | "add" | "list" | "remove" | "preview" | "visual_preview", payload: unknown) =>
    invoke(`conversation_framework_attachment_${verb}`, `conversation.framework.attachment.${verb}`, payload);
  return {
    async select(request, source) {
      if (!Number.isInteger(request.limit) || request.limit < 1 || request.limit > INTERACTIVE_ATTACHMENT_LIMIT)
        throw new DesktopRuntimeError("conversation.attachment_request_invalid", "");
      const shortcut = source?.kind === "drop" ? { kind: "drop", drop_ref: source.drop_ref }
        : source?.kind === "clipboard" ? { kind: "clipboard", image: await encodeConversationClipboardImage(source.image, LOCAL_CLIPBOARD_IMAGE_LIMIT) }
        : undefined;
      if (shortcut?.kind === "drop" && !interactiveAttachmentId(shortcut.drop_ref))
        throw new DesktopRuntimeError("conversation.attachment_request_invalid", "");
      const result = await command("select", shortcut === undefined ? request : { ...request, shortcut });
      if (!object(result) || result.request_id !== request.request_id || !Array.isArray(result.items) || result.items.length > request.limit ||
        (result.status !== "selected" && result.status !== "cancelled") ||
        (result.status === "selected") !== (result.items.length > 0)) return unconfirmed();
      const items = result.items.map(readSelected);
      if (new Set(items.map((item) => item.selection_ref)).size !== items.length) return unconfirmed();
      return { request_id: request.request_id, status: result.status, items };
    },
    async add(request) {
      const result = await command("add", request);
      if (!object(result) || result.request_id !== request.request_id) return unconfirmed();
      const item = readAttachment(result.attachment);
      if (item.id !== request.request_id) return unconfirmed();
      return item;
    },
    async list(scope, cursor = null, limit = 50) {
      const result = await command("list", { ...scope, cursor, limit });
      if (!object(result) || !Array.isArray(result.attachments) || result.attachments.length > limit ||
        (result.next_cursor !== null && (!interactiveAttachmentId(result.next_cursor) || result.next_cursor === cursor ||
          result.attachments.length !== limit))) return unconfirmed();
      const attachments = result.attachments.map(readAttachment);
      if (attachments.some((item, index) => item.id <= (attachments[index - 1]?.id ?? cursor ?? "")) ||
        (result.next_cursor !== null && result.next_cursor !== attachments.at(-1)?.id)) return unconfirmed();
      return { attachments, nextCursor: result.next_cursor };
    },
    async remove(request) {
      const result = await command("remove", request);
      if (!object(result) || result.request_id !== request.request_id || result.attachment_id !== request.attachment_id ||
        result.removed !== true) return unconfirmed();
      return { request_id: request.request_id, attachment_id: request.attachment_id, removed: true };
    },
    async preview(scope, attachmentId) {
      const result = await command("preview", { ...scope, attachment_id: attachmentId, max_bytes: CONVERSATION_PREVIEW_BYTE_LIMIT });
      if (!object(result) || result.attachment_id !== attachmentId) return unconfirmed();
      return checkedConversationPreview(result.bytes_base64, result.truncated);
    },
    async previewVisual(scope, attachmentId, signal) {
      let bytes: Uint8Array<ArrayBuffer> | undefined;
      let expected_sha256: string | null = null;
      for (let offset = 0; bytes === undefined || offset < bytes.length; offset += visualChunkSize) {
        signal.throwIfAborted();
        const result = await command("visual_preview", { ...scope, attachment_id: attachmentId, offset, expected_sha256 });
        signal.throwIfAborted();
        if (!object(result) || result.attachment_id !== attachmentId || result.offset !== offset ||
          !size(result.size_bytes) || result.size_bytes < 1 || result.size_bytes > visualPreviewLimit ||
          typeof result.sha256 !== "string" || !/^[a-f0-9]{64}$/u.test(result.sha256)) return unconfirmed();
        bytes ??= new Uint8Array(result.size_bytes);
        expected_sha256 ??= result.sha256;
        if (result.size_bytes !== bytes.length || result.sha256 !== expected_sha256) return unconfirmed();
        const length = Math.min(visualChunkSize, bytes.length - offset);
        const chunk = decodePreviewBytes(result.bytes_base64, length);
        if (chunk.length !== length) return unconfirmed();
        bytes.set(chunk, offset);
      }
      if (bytes === undefined) return unconfirmed();
      const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
      signal.throwIfAborted();
      if (Array.from(digest, (byte) => byte.toString(16).padStart(2, "0")).join("") !== expected_sha256) return unconfirmed();
      return { bytes, truncated: false };
    },
  };
}

export const interactiveAttachmentRuntime = createInteractiveAttachmentRuntime(invokeDesktopCommand);
