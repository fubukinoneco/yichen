import type { AttachmentPreview } from "./beichen-runtime.js";
import {
  isConversationMediaRef,
  type ConversationMediaRefV1,
  type ConversationContentAttachmentV1,
  readConversationContent,
} from "./conversation-content.js";
import { invokeDesktopCommand } from "./ipc-client.js";
import { withConversationFileSelection } from "./conversation-file-selection.js";
import { CONVERSATION_CLIPBOARD_IMAGE_COMMAND, CONVERSATION_CLIPBOARD_IMAGE_INVOKE,
  encodeConversationClipboardImage } from "./conversation-attachment-ingress.js";

type ConversationFilePicker = Parameters<typeof withConversationFileSelection>[3];
const TRANSFER_FILE_LIMIT = 32 * 1024 * 1024;

// Kept alongside the native file port until the consolidated contract export.
export type ConversationFileRefV1 = Readonly<{
  version: 1;
  file_id: string;
  sha256: string;
  byte_length: number;
  mime_type: string;
}>;
export type ConversationFileAttachmentV1 = Readonly<{
  file_ref: ConversationFileRefV1;
  display_name: string;
}>;
export type ConversationFilesCapabilitiesV1 = Readonly<{
  version: 1;
  capability: "conversation.files.v1";
  max_file_bytes: number;
  max_files: number;
}>;
export type ConversationFileMetadataPageV1 = Readonly<{
  version: 1;
  conversation_id: string;
  messages: readonly Readonly<{
    message_id: string;
    files: readonly ConversationFileAttachmentV1[];
  }>[];
}>;
export type ConversationFileDownloadResultV1 = Readonly<{
  version: 1;
  status: "saved" | "cancelled";
  file_name: string | null;
  byte_length: number | null;
}>;

export function conversationFileLegacyBody(text: string, files: readonly ConversationFileAttachmentV1[]): string {
  return [...(text.trim() === "" ? [] : [text]), ...files.map((file) => `[文件：${file.display_name}]`)].join("\n");
}

export function conversationFileMessageText(body: string, files: readonly ConversationFileAttachmentV1[]): string {
  if (files.length === 0) return body;
  const suffix = conversationFileLegacyBody("", files);
  if (body === suffix) return "";
  return body.endsWith(`\n${suffix}`) ? body.slice(0, -suffix.length - 1) : body;
}

export type ConversationMediaPreviewContext = Readonly<{
  workspace_id: string;
  scope: "personal" | "server" | "framework";
  conversation_id: string;
  message_id: string;
}>;

export function conversationPreviewLeaseId(value: unknown): string | null {
  if (typeof value !== "object" || value === null || Array.isArray(value) || !("preview_id" in value)) return null;
  const id = value.preview_id;
  return typeof id === "string" && /^preview-[A-Za-z0-9_-]+$/u.test(id) ? id : null;
}

export function validBoundConversationPreview(
  value: unknown,
  reference: Readonly<{ byte_length: number; mime_type: string }>,
): value is AttachmentPreview {
  const id = conversationPreviewLeaseId(value);
  if (id === null) return false;
  const preview = value as AttachmentPreview;
  return preview.size_bytes === reference.byte_length && preview.mime_type === reference.mime_type &&
    (preview.url === `http://yichen-attachment.localhost/${id}` || preview.url === `yichen-attachment://localhost/${id}`);
}

async function releaseConversationPreview(previewId: string, invoke = invokeDesktopCommand): Promise<void> {
  await invoke("beichen_conversation_attachment_preview_release", "beichen.conversation_attachment_preview_release",
    { preview_id: previewId });
}

export function createConversationMediaPreviewPort(
  context: ConversationMediaPreviewContext,
  invoke = invokeDesktopCommand,
) {
  return {
    open(media: ConversationMediaRefV1): Promise<AttachmentPreview> {
      if (!isConversationMediaRef(media))
        return Promise.reject(
          new Error("Invalid conversation media reference"),
        );
      return invoke(
        "beichen_conversation_media_preview_open",
        "beichen.conversation_media_preview_open",
        { ...context, media_ref: media },
      );
    },
    release: (previewId: string) => releaseConversationPreview(previewId, invoke),
    download(media: ConversationMediaRefV1) {
      if (!isConversationMediaRef(media)) return Promise.reject(new Error("Invalid conversation media reference"));
      return downloadConversationFile(context, { kind: "image", media_ref: media }, invoke);
    },
  };
}

export function downloadConversationFile(
  context: ConversationMediaPreviewContext,
  reference:
    | Readonly<{ kind: "file"; file_ref: ConversationFileRefV1 }>
    | Readonly<{ kind: "image"; media_ref: ConversationMediaRefV1 }>,
  invoke = invokeDesktopCommand,
): Promise<ConversationFileDownloadResultV1> {
  if (context.scope === "framework" && reference.kind !== "image") {
    return Promise.reject(new Error("Framework conversation download is image-only"));
  }
  return invoke(
    "beichen_conversation_file_download",
    "beichen.conversation_file_download",
    { ...context, reference },
  );
}

export function createConversationFilePreviewPort(
  context: ConversationMediaPreviewContext,
  fileRef: ConversationFileRefV1,
  invoke = invokeDesktopCommand,
) {
  return {
    async openAttachmentPreview(attachmentId: string): Promise<AttachmentPreview> {
      if (attachmentId !== fileRef.file_id || context.scope === "framework")
        throw new Error("Invalid conversation file preview context");
      const payload = { ...context, reference: { kind: "file" as const, file_ref: fileRef } };
      const preview = await invoke<typeof payload, AttachmentPreview>(
        "beichen_conversation_file_preview_open", "beichen.conversation_file_preview_open", payload);
      if (!validBoundConversationPreview(preview, fileRef)) {
        const id = conversationPreviewLeaseId(preview);
        if (id !== null) void releaseConversationPreview(id, invoke).catch(() => undefined);
        throw new Error("Invalid conversation file preview receipt");
      }
      return preview;
    },
    releaseAttachmentPreview: (previewId: string) => releaseConversationPreview(previewId, invoke),
  };
}

export async function selectConversationFiles(
  remaining = 4,
  invoke = invokeDesktopCommand,
  picker?: ConversationFilePicker,
): Promise<readonly ConversationFileAttachmentV1[]> {
  const request = {
    request_id: `conversation-files-${crypto.randomUUID()}`,
    mode: "files" as const,
    multiple: true,
    recursive: false,
    title: "添加附件",
    filters: [],
    purpose: "conversation.file_prepare",
  };
  return withConversationFileSelection(request, {
    remaining, maxFileBytes: TRANSFER_FILE_LIMIT,
    invalidSelectionText: "每条消息最多添加 4 个附件，每个附件不能超过 32 MB。",
  }, async (itemRefs) => {
    const result = await invoke<
      Readonly<{ item_refs: readonly string[] }>,
      Readonly<{ version: 1; files: readonly ConversationFileAttachmentV1[] }>
    >("beichen_conversation_file_prepare", "beichen.conversation_file_prepare", { item_refs: itemRefs });
    return result.files;
  }, picker);
}

export async function selectConversationImages(remaining=4,invoke=invokeDesktopCommand,
  picker?:ConversationFilePicker):Promise<readonly ConversationContentAttachmentV1[]> {
  const request={request_id:`conversation-images-${crypto.randomUUID()}`,mode:"files" as const,multiple:true,recursive:false,
    title:"添加图片",filters:[{name:"图片",extensions:["png","jpg","jpeg","webp","gif"]}],purpose:"conversation.image_prepare"};
  return withConversationFileSelection(request, {
    remaining, maxFileBytes: TRANSFER_FILE_LIMIT,
    invalidSelectionText: "每条消息最多添加 4 张图片，每张图片不能超过 32 MB。",
  }, async (refs) => {
    const result=await invoke<Readonly<{item_refs:readonly string[]}>,Readonly<{version:number;attachments:readonly ConversationContentAttachmentV1[]}>>(
      "beichen_conversation_image_prepare","beichen.conversation_image_prepare",{item_refs:refs});
    if (result.version !== 1 || result.attachments.length !== refs.length) throw new Error("图片准备回执无效。");
    const content=readConversationContent({version:1,parts:result.attachments.map((attachment,index) => ({kind:"attachment",part_id:`image-${index}`,attachment}))});
    return content.parts.flatMap((part) => part.kind === "attachment" ? [part.attachment] : []);
  }, picker);
}

export async function preparePastedConversationImage(file: File, invoke = invokeDesktopCommand): Promise<ConversationContentAttachmentV1> {
  const image = await encodeConversationClipboardImage(file, TRANSFER_FILE_LIMIT);
  const result = await invoke<Readonly<{ image: typeof image; destination: { kind: "message" } }>,
    Readonly<{ kind: string; attachment: ConversationContentAttachmentV1 }>>(
    CONVERSATION_CLIPBOARD_IMAGE_INVOKE, CONVERSATION_CLIPBOARD_IMAGE_COMMAND, { image, destination: { kind: "message" } });
  if (result.kind !== "message") throw new Error("图片准备回执无效。");
  const part = readConversationContent({ version: 1, parts: [{ kind: "attachment", part_id: "image-0", attachment: result.attachment }] }).parts[0];
  if (part?.kind !== "attachment" || part.attachment.media_ref.byte_length !== file.size ||
    part.attachment.media_ref.mime_type !== file.type) throw new Error("图片准备回执无效。");
  return part.attachment;
}
