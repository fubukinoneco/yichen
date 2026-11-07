import type { AttachmentPreview } from "./beichen-runtime.js";
import {
  isConversationMediaRef,
  type ConversationMediaRefV1,
  type ConversationContentAttachmentV1,
  readConversationContent,
} from "./conversation-content.js";
import { invokeDesktopCommand } from "./ipc-client.js";
import {
  releaseSystemFileReferences,
  selectSystemFiles,
} from "../tools/system-file-picker.js";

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

export function createConversationMediaPreviewPort(
  context: ConversationMediaPreviewContext,
) {
  return {
    open(media: ConversationMediaRefV1): Promise<AttachmentPreview> {
      if (!isConversationMediaRef(media))
        return Promise.reject(
          new Error("Invalid conversation media reference"),
        );
      return invokeDesktopCommand(
        "beichen_conversation_media_preview_open",
        "beichen.conversation_media_preview_open",
        { ...context, media_ref: media },
      );
    },
    async release(previewId: string): Promise<void> {
      await invokeDesktopCommand(
        "beichen_conversation_attachment_preview_release",
        "beichen.conversation_attachment_preview_release",
        { preview_id: previewId },
      );
    },
    ...(context.scope === "framework" ? {} : {
      download(media: ConversationMediaRefV1) {
        return downloadConversationFile(context, { kind: "image", media_ref: media });
      },
    }),
  };
}

export function downloadConversationFile(
  context: ConversationMediaPreviewContext,
  reference:
    | Readonly<{ kind: "file"; file_ref: ConversationFileRefV1 }>
    | Readonly<{ kind: "image"; media_ref: ConversationMediaRefV1 }>,
): Promise<ConversationFileDownloadResultV1> {
  return invokeDesktopCommand(
    "beichen_conversation_file_download",
    "beichen.conversation_file_download",
    { ...context, reference },
  );
}

export function createConversationFilePreviewPort(
  context: ConversationMediaPreviewContext,
  file: ConversationFileAttachmentV1,
  invoke = invokeDesktopCommand,
) {
  return {
    openAttachmentPreview(attachmentId: string): Promise<AttachmentPreview> {
      if (attachmentId !== file.file_ref.file_id || context.scope === "framework")
        return Promise.reject(new Error("Invalid conversation file preview context"));
      return invoke("beichen_conversation_file_preview_open", "beichen.conversation_file_preview_open",
        { ...context, reference: { kind: "file" as const, file_ref: file.file_ref } });
    },
    async releaseAttachmentPreview(previewId: string): Promise<void> {
      await invoke("beichen_conversation_attachment_preview_release", "beichen.conversation_attachment_preview_release",
        { preview_id: previewId });
    },
  };
}

export async function selectConversationFiles(
  remaining = 4,
  invoke = invokeDesktopCommand,
  picker = { select: selectSystemFiles, release: releaseSystemFileReferences },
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
  const selection = await picker.select(request);
  const itemRefs = selection.items.map((item) => item.item_ref);
  try {
    if (selection.status === "cancelled") return [];
    if (selection.request_id !== request.request_id || selection.status !== "selected" ||
      selection.items.length === 0 || selection.items.length > remaining ||
      selection.items.some((item) => item.kind !== "file" ||
        (item.size_bytes != null && item.size_bytes > 32 * 1024 * 1024))) {
      throw new Error("每条消息最多添加 4 个附件，每个附件不能超过 32 MB。");
    }
    const result = await invoke<
      Readonly<{ item_refs: string[] }>,
      Readonly<{ version: 1; files: readonly ConversationFileAttachmentV1[] }>
    >("beichen_conversation_file_prepare", "beichen.conversation_file_prepare", { item_refs: itemRefs });
    return result.files;
  } finally {
    if (itemRefs.length > 0) await picker.release(itemRefs).catch(() => undefined);
  }
}

export async function selectConversationImages(remaining=4,invoke=invokeDesktopCommand,
  picker={select:selectSystemFiles,release:releaseSystemFileReferences}):Promise<readonly ConversationContentAttachmentV1[]> {
  const request={request_id:`conversation-images-${crypto.randomUUID()}`,mode:"files" as const,multiple:true,recursive:false,
    title:"添加图片",filters:[{name:"图片",extensions:["png","jpg","jpeg","webp","gif"]}],purpose:"conversation.image_prepare"};
  const selection=await picker.select(request), refs=selection.items.map((item) => item.item_ref);
  try {
    if (selection.status === "cancelled") return [];
    if (selection.request_id !== request.request_id || selection.status !== "selected" || selection.items.length === 0 || selection.items.length>remaining
      || selection.items.some((item) => item.kind !== "file" || (item.size_bytes != null && item.size_bytes>32*1024*1024)))
      throw new Error("每条消息最多添加 4 张图片，每张图片不能超过 32 MB。");
    const result=await invoke<Readonly<{item_refs:string[]}>,Readonly<{version:number;attachments:readonly ConversationContentAttachmentV1[]}>>(
      "beichen_conversation_image_prepare","beichen.conversation_image_prepare",{item_refs:refs});
    if (result.version !== 1 || result.attachments.length !== refs.length) throw new Error("图片准备回执无效。");
    const content=readConversationContent({version:1,parts:result.attachments.map((attachment,index) => ({kind:"attachment",part_id:`image-${index}`,attachment}))});
    return content.parts.flatMap((part) => part.kind === "attachment" ? [part.attachment] : []);
  } finally {if (refs.length>0) await picker.release(refs).catch(() => undefined);}
}
