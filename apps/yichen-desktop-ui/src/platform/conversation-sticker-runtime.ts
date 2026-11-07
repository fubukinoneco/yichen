import type {
  BeichenConversationAttachment,
  SystemFilePickerRequest,
} from "../../../../.tmp/yichen-contracts/index.js";
import type { AiConversationAttachment } from "../ai/ai-floating-state.js";
import {
  releaseSystemFileReferences,
  selectSystemFiles,
} from "../tools/system-file-picker.js";
import {
  fromWireAttachment,
  type AttachmentPreview,
} from "./beichen-runtime.js";
import {
  canonicalConversationJson,
  isConversationAttachmentMetadata,
  readConversationContent,
  type ConversationContentAttachmentV1,
} from "./conversation-content.js";
import { invokeDesktopCommand } from "./ipc-client.js";

export type ConversationStickerItem = Readonly<{
  id: string;
  tags: readonly string[];
  small: Readonly<{
    mime_type: string;
    size_bytes: number;
    width: number;
    height: number;
    animated: boolean;
  }> | null;
  small_error: string | null;
}>;
export type ConversationStickerStage = Readonly<{
  attachment: AiConversationAttachment;
  contentAttachment: ConversationContentAttachmentV1;
}>;
export type ConversationStickerPreview = AttachmentPreview &
  Readonly<{ attachment_id: string }>;
export type ConversationStickerQuery = Readonly<{
  total: number;
  items: readonly ConversationStickerItem[];
}>;
export type ConversationStickerRuntimePort = Readonly<{
  query: (query: string, offset?: number) => Promise<ConversationStickerQuery>;
  import: (tags: readonly string[]) => Promise<ConversationStickerItem | null>;
  update: (
    id: string,
    tags: readonly string[],
  ) => Promise<ConversationStickerItem>;
  delete: (id: string) => Promise<void>;
  preview: (id: string) => Promise<ConversationStickerPreview>;
  release: (preview: ConversationStickerPreview) => Promise<void>;
  stage: (id: string) => Promise<ConversationStickerStage>;
}>;

function object(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

export function normalizeConversationStickerTags(
  tags: readonly string[],
): string[] {
  const normalized = [...new Set(tags.map((tag) => tag.trim()))];
  if (
    !isConversationAttachmentMetadata({
      sticker: { id: "selected", tags: normalized },
    })
  )
    throw new Error("Invalid sticker tags");
  return normalized;
}

export function readConversationStickerItem(
  value: unknown,
): ConversationStickerItem {
  if (
    !object(value) ||
    Object.keys(value).some(
      (key) => !["id", "tags", "small", "small_error"].includes(key),
    ) ||
    !isConversationAttachmentMetadata({
      sticker: { id: value.id, tags: value.tags },
    }) ||
    !(value.small_error === null || typeof value.small_error === "string")
  )
    throw new Error("Invalid local sticker item");
  if (value.small !== null) {
    if (!object(value.small)) throw new Error("Invalid local sticker image");
    const small = value.small;
    const edge = small.animated === true ? 320 : 512;
    const bytes = small.animated === true ? 1024 * 1024 : 512 * 1024;
    if (
      Object.keys(small).some(
        (key) =>
          !["mime_type", "size_bytes", "width", "height", "animated"].includes(
            key,
          ),
      ) ||
      !["image/gif", "image/jpeg", "image/png", "image/webp"].includes(
        String(small.mime_type),
      ) ||
      typeof small.animated !== "boolean" ||
      (small.animated && small.mime_type === "image/jpeg") ||
      !Number.isSafeInteger(small.size_bytes) ||
      Number(small.size_bytes) < 1 ||
      Number(small.size_bytes) > bytes ||
      !Number.isSafeInteger(small.width) ||
      Number(small.width) < 1 ||
      Number(small.width) > edge ||
      !Number.isSafeInteger(small.height) ||
      Number(small.height) < 1 ||
      Number(small.height) > edge
    )
      throw new Error("Invalid local sticker image");
  }
  return value as ConversationStickerItem;
}

export function readConversationStickerQuery(
  value: unknown,
): ConversationStickerQuery {
  if (
    !object(value) ||
    !Number.isSafeInteger(value.total) ||
    Number(value.total) < 0 ||
    !Array.isArray(value.items) ||
    value.items.length > 100 ||
    value.items.length > Number(value.total)
  )
    throw new Error("Invalid local sticker query");
  const items = value.items.map(readConversationStickerItem);
  if (new Set(items.map((item) => item.id)).size !== items.length)
    throw new Error("Duplicate local sticker items");
  return { total: Number(value.total), items };
}

export function readConversationStickerStage(
  value: unknown,
  id: string,
): ConversationStickerStage {
  if (!object(value) || !object(value.attachment))
    throw new Error("Invalid local sticker stage");
  const content = readConversationContent({
    version: 1,
    parts: [
      {
        kind: "attachment",
        part_id: "selected",
        attachment: value.content_attachment,
      },
    ],
  });
  const part = content.parts[0];
  if (
    part?.kind !== "attachment" ||
    part.attachment.metadata.sticker?.id !== id
  )
    throw new Error("Local sticker selection changed");
  const wire = value.attachment;
  if (
    typeof wire.attachment_id !== "string" ||
    wire.attachment_id.length === 0 ||
    typeof wire.transfer_id !== "string" ||
    wire.transfer_id.length === 0 ||
    wire.media_kind !== "image" ||
    wire.temporary !== false ||
    wire.display_name !== part.attachment.display_name ||
    wire.mime_type !== part.attachment.media_ref.mime_type ||
    wire.size_bytes !== part.attachment.media_ref.byte_length ||
    !Array.isArray(wire.capabilities) ||
    !wire.capabilities.includes("preview") ||
    canonicalConversationJson(wire.metadata) !==
      canonicalConversationJson(part.attachment.metadata)
  )
    throw new Error("Local sticker attachment mismatch");
  return {
    attachment: fromWireAttachment(
      wire as unknown as BeichenConversationAttachment,
    ),
    contentAttachment: part.attachment,
  };
}

export function createConversationStickerRuntime(
  invoke: typeof invokeDesktopCommand = invokeDesktopCommand,
  picker: Readonly<{
    select: typeof selectSystemFiles;
    release: typeof releaseSystemFileReferences;
  }> = { select: selectSystemFiles, release: releaseSystemFileReferences },
): ConversationStickerRuntimePort {
  return {
    async query(query, offset = 0) {
      return readConversationStickerQuery(
        await invoke(
          "conversation_sticker_query",
          "conversation.sticker_query",
          { query, limit: 30, offset },
        ),
      );
    },
    async import(tags) {
      const normalized = normalizeConversationStickerTags(tags);
      const request: SystemFilePickerRequest = {
        request_id: `sticker-${crypto.randomUUID()}`,
        mode: "files",
        multiple: false,
        recursive: false,
        title: "\u5bfc\u5165\u8868\u60c5\u5305",
        filters: [
          {
            name: "\u56fe\u7247",
            extensions: ["gif", "jpeg", "jpg", "png", "webp"],
          },
        ],
        purpose: "conversation.sticker_import",
      };
      const selection = await picker.select(request);
      const refs = selection.items.map((item) => item.item_ref);
      try {
        if (selection.status === "cancelled") return null;
        const item = selection.items[0];
        if (
          selection.request_id !== request.request_id ||
          selection.status !== "selected" ||
          selection.items.length !== 1 ||
          item?.kind !== "file"
        )
          throw new Error("Invalid sticker file selection");
        return readConversationStickerItem(
          await invoke(
            "conversation_sticker_import",
            "conversation.sticker_import",
            { item_ref: item.item_ref, tags: normalized },
          ),
        );
      } finally {
        if (refs.length > 0) await picker.release(refs).catch(() => undefined);
      }
    },
    async update(id, tags) {
      return readConversationStickerItem(
        await invoke(
          "conversation_sticker_update",
          "conversation.sticker_update",
          { id, tags: normalizeConversationStickerTags(tags) },
        ),
      );
    },
    async delete(id) {
      const result = await invoke<{ id: string }, { deleted: boolean }>(
        "conversation_sticker_delete",
        "conversation.sticker_delete",
        { id },
      );
      if (result.deleted !== true)
        throw new Error("Sticker deletion was not confirmed");
    },
    preview(id) {
      return invoke(
        "conversation_sticker_preview_open",
        "conversation.sticker_preview_open",
        { id },
      );
    },
    async release(preview) {
      await invoke(
        "beichen_conversation_attachment_preview_release",
        "beichen.conversation_attachment_preview_release",
        { preview_id: preview.preview_id },
      );
    },
    async stage(id) {
      return readConversationStickerStage(
        await invoke(
          "conversation_sticker_stage",
          "conversation.sticker_stage",
          { id },
        ),
        id,
      );
    },
  };
}

export const conversationStickerRuntime = createConversationStickerRuntime();
