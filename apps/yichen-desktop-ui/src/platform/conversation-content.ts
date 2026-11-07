import type {
  ConversationAttachmentMetadataV1,
  ConversationContentAttachmentV1,
  ConversationContentCapabilitiesV1,
  ConversationContentPartV1,
  ConversationContentV1,
  ConversationMediaRefV1,
} from "../../../../.tmp/yichen-contracts/index.js";

export type {
  ConversationAttachmentMetadataV1,
  ConversationContentAttachmentV1,
  ConversationContentCapabilitiesV1,
  ConversationContentPartV1,
  ConversationContentV1,
  ConversationMediaRefV1,
};

const IMAGE_MIME_TYPES = new Set([
  "image/gif",
  "image/jpeg",
  "image/png",
  "image/webp",
]);
const utf8 = new TextEncoder();

function record(value: unknown): value is Record<string, unknown> {
  if (value === null || typeof value !== "object" || Array.isArray(value))
    return false;
  const prototype = Object.getPrototypeOf(value);
  return prototype === Object.prototype || prototype === null;
}

function fields(
  value: Record<string, unknown>,
  required: readonly string[],
  optional: readonly string[] = [],
): boolean {
  return (
    required.every((key) => Object.hasOwn(value, key)) &&
    Object.keys(value).every(
      (key) => required.includes(key) || optional.includes(key),
    )
  );
}

function integer(value: unknown, minimum: number, maximum: number): boolean {
  return (
    Number.isSafeInteger(value) &&
    Number(value) >= minimum &&
    Number(value) <= maximum
  );
}

function visible(value: unknown, maximum: number): value is string {
  return (
    typeof value === "string" &&
    value.trim().length > 0 &&
    Array.from(value).length <= maximum &&
    !/[\u0000-\u001f\u007f-\u009f]/u.test(value)
  );
}

function partId(value: unknown): value is string {
  return (
    typeof value === "string" &&
    value.length > 0 &&
    value.length <= 128 &&
    /^[\u0000-\u007f]+$/u.test(value) &&
    !/\s/u.test(value)
  );
}

export function isConversationMediaRef(
  value: unknown,
): value is ConversationMediaRefV1 {
  return (
    record(value) &&
    fields(value, [
      "version",
      "media_id",
      "sha256",
      "byte_length",
      "mime_type",
      "width",
      "height",
      "animated",
    ]) &&
    value.version === 1 &&
    typeof value.media_id === "string" &&
    /^[0-9a-f]{32}$/u.test(value.media_id) &&
    typeof value.sha256 === "string" &&
    /^[0-9a-f]{64}$/u.test(value.sha256) &&
    integer(value.byte_length, 1, 32 * 1024 * 1024) &&
    typeof value.mime_type === "string" &&
    IMAGE_MIME_TYPES.has(value.mime_type) &&
    integer(value.width, 1, 16_384) &&
    integer(value.height, 1, 16_384) &&
    Number(value.width) * Number(value.height) <= 64 * 1024 * 1024 &&
    typeof value.animated === "boolean" &&
    !(value.animated && value.mime_type === "image/jpeg")
  );
}

function isAttachment(
  value: unknown,
): value is ConversationContentAttachmentV1 {
  if (
    !record(value) ||
    !fields(value, ["media_ref", "display_name", "metadata"]) ||
    !isConversationMediaRef(value.media_ref) ||
    !visible(value.display_name, 255) ||
    !isConversationAttachmentMetadata(value.metadata)
  )
    return false;
  const meme = value.metadata.meme;
  if (value.metadata.sticker != null || meme?.variant === "small") {
    const edge = value.media_ref.animated ? 320 : 512;
    const bytes = value.media_ref.animated ? 1024 * 1024 : 512 * 1024;
    if (
      value.media_ref.width > edge ||
      value.media_ref.height > edge ||
      value.media_ref.byte_length > bytes
    )
      return false;
  }
  return true;
}

export function isConversationAttachmentMetadata(
  value: unknown,
): value is ConversationAttachmentMetadataV1 {
  if (!record(value) || !fields(value, [], ["meme", "sticker"])) return false;
  const meme = value.meme;
  const sticker = value.sticker;
  if (meme != null && sticker != null) return false;
  if (
    meme !== undefined &&
    meme !== null &&
    (!record(meme) ||
      !fields(meme, ["id", "category", "tags", "variant"]) ||
      !visible(meme.id, 128) ||
      !visible(meme.category, 32) ||
      !Array.isArray(meme.tags) ||
      !meme.tags.every((tag) => visible(tag, 32)) ||
      new Set(meme.tags).size !== meme.tags.length ||
      (meme.variant !== "small" && meme.variant !== "original"))
  )
    return false;
  if (
    sticker != null &&
    (!record(sticker) ||
      !fields(sticker, ["id", "tags"]) ||
      !partId(sticker.id) ||
      !Array.isArray(sticker.tags) ||
      sticker.tags.length < 1 ||
      sticker.tags.length > 64 ||
      !sticker.tags.every((tag) => visible(tag, 32) && tag.trim() === tag) ||
      new Set(sticker.tags).size !== sticker.tags.length)
  )
    return false;
  return utf8.encode(JSON.stringify(value)).byteLength <= 16_000;
}

function isPart(value: unknown): value is ConversationContentPartV1 {
  if (!record(value) || !partId(value.part_id)) return false;
  if (value.kind === "text") {
    return (
      fields(value, ["kind", "part_id", "text"]) &&
      typeof value.text === "string" &&
      value.text.length > 0
    );
  }
  return (
    value.kind === "attachment" &&
    fields(value, ["kind", "part_id", "attachment"]) &&
    isAttachment(value.attachment)
  );
}

export function conversationContentLegacyBody(
  content: ConversationContentV1,
): string {
  return content.parts
    .map((part) => {
      if (part.kind === "text") return part.text;
      const meme = part.attachment.metadata.meme;
      const sticker = part.attachment.metadata.sticker;
      if (sticker != null)
        return `[\u8868\u60c5\u5305\uff1a${sticker.tags.join("\uff1b")}]`;
      return meme == null
        ? `[\u56fe\u7247\uff1a${part.attachment.display_name}]`
        : `[\u8868\u60c5\u5305\uff1a${meme.category}\uff1b${meme.id}]`;
    })
    .join("");
}

export function isConversationContent(
  value: unknown,
): value is ConversationContentV1 {
  if (
    !record(value) ||
    !fields(value, ["version", "parts"]) ||
    value.version !== 1 ||
    !Array.isArray(value.parts) ||
    value.parts.length < 1 ||
    value.parts.length > 40 ||
    !value.parts.every(isPart) ||
    new Set(value.parts.map((part) => part.part_id)).size !==
      value.parts.length ||
    value.parts.filter((part) => part.kind === "attachment").length > 4
  )
    return false;
  const projection = conversationContentLegacyBody(
    value as ConversationContentV1,
  );
  return (
    projection.trim().length > 0 &&
    utf8.encode(JSON.stringify(value)).byteLength <= 160 * 1024
  );
}

export function readConversationContent(
  value: unknown,
  legacyBody?: string,
): ConversationContentV1 {
  if (
    !isConversationContent(value) ||
    (legacyBody !== undefined &&
      conversationContentLegacyBody(value) !== legacyBody)
  )
    throw new Error("Invalid conversation content");
  return value;
}

export function readConversationContentMessage<Message>(
  value: unknown,
  readMessage: (value: unknown) => Message,
  legacyBody: (message: Message) => string,
): Message & Readonly<{ content: ConversationContentV1 }> {
  if (!record(value) || !fields(value, ["message", "content"]))
    throw new Error("Invalid conversation content message");
  const message = readMessage(value.message);
  const content = readConversationContent(value.content, legacyBody(message));
  return { ...message, content };
}

export function readConversationContentCapabilities(
  value: unknown,
): ConversationContentCapabilitiesV1 {
  if (
    !record(value) ||
    !fields(value, [
      "version",
      "capability",
      "mime_types",
      "max_media_bytes",
      "max_images",
      "max_parts",
    ]) ||
    value.version !== 1 ||
    value.capability !== "conversation.media.v1" ||
    !Array.isArray(value.mime_types) ||
    value.mime_types.length < 1 ||
    !value.mime_types.every(
      (mime) => typeof mime === "string" && IMAGE_MIME_TYPES.has(mime),
    ) ||
    new Set(value.mime_types).size !== value.mime_types.length ||
    !integer(value.max_media_bytes, 1, 32 * 1024 * 1024) ||
    !integer(value.max_images, 1, 4) ||
    !integer(value.max_parts, 1, 40)
  )
    throw new Error("Invalid conversation content capabilities");
  return value as ConversationContentCapabilitiesV1;
}

export function canonicalConversationJson(value: unknown): string {
  const canonical = (entry: unknown): unknown =>
    Array.isArray(entry)
      ? entry.map(canonical)
      : record(entry)
        ? Object.fromEntries(
            Object.keys(entry)
              .sort()
              .map((key) => [key, canonical(entry[key])]),
          )
        : entry;
  return JSON.stringify(canonical(value));
}

export function composeHumanConversationContent(
  text: string,
  attachments: readonly ConversationContentAttachmentV1[],
): ConversationContentV1 {
  const content: ConversationContentV1 = {
    version: 1,
    parts: [
      ...(text.length === 0
        ? []
        : [{ kind: "text" as const, part_id: "text-body", text }]),
      ...attachments.map(
        (attachment, index): ConversationContentPartV1 => ({
          kind: "attachment",
          part_id: `image-${index}-${attachment.media_ref.media_id}`,
          attachment,
        }),
      ),
    ],
  };
  readConversationContent(content);
  const body = conversationContentLegacyBody(content);
  if (body.length > 4_000 || utf8.encode(body).byteLength > 16_000)
    throw new Error("Conversation message exceeds the text budget");
  return content;
}
