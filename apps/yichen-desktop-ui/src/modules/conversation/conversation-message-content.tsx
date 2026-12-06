import { useMemo } from "react";
import { X } from "lucide-react";
import { ConversationContentBody, ConversationFileCard, conversationFilePresentation } from "../../ai/conversation-content.js";
import type { ConversationContentV1 } from "../../platform/conversation-content.js";
import type { ConversationContentAttachmentV1 } from "../../platform/conversation-content.js";
import { beichenRuntime } from "../../platform/beichen-runtime.js";
import { ConversationDraftFiles } from "./conversation-file-drafts.js";
import {
  createConversationMediaPreviewPort,
  createConversationFilePreviewPort,
  conversationFileMessageText,
  downloadConversationFile,
  type ConversationFileAttachmentV1,
  type ConversationMediaPreviewContext,
} from "../../platform/conversation-media-runtime.js";

export function ConversationMessageContent({
  content,
  legacyText,
  workspaceId,
  scope,
  conversationId,
  messageId,
  files,
  remote = false,
}: Readonly<{
  content?: ConversationContentV1;
  legacyText: string;
  workspaceId: string;
  scope: ConversationMediaPreviewContext["scope"];
  conversationId: string;
  messageId: string;
  files?: readonly ConversationFileAttachmentV1[];
  remote?: boolean;
}>) {
  const previewPort = useMemo(
    () =>
      conversationId.length === 0
        ? undefined
        : createConversationMediaPreviewPort({
            workspace_id: workspaceId,
            scope,
            conversation_id: conversationId,
            message_id: messageId,
          }),
    [workspaceId, scope, conversationId, messageId],
  );
  const firstPart = content?.parts[0];
  const legacyFileProjection = files !== undefined && files.length > 0 &&
    content?.parts.length === 1 && firstPart?.kind === "text" &&
    firstPart.part_id === `legacy-${messageId}` && firstPart.text === legacyText;
  return (
    <>
      <ConversationContentBody
        legacyText={files === undefined ? legacyText : conversationFileMessageText(legacyText, files)}
        {...(content === undefined || legacyFileProjection ? {} : { parts: content.parts })}
        {...(previewPort === undefined ? {} : { previewPort })}
        ordinaryAttachments={remote ? "download" : "preview"}
      />
      {files === undefined ? null : <ConversationFileGroups files={files} context={{workspace_id:workspaceId,scope,conversation_id:conversationId,message_id:messageId}} />}
    </>
  );
}

function ConversationFileGroups({files,context}: Readonly<{
  files:readonly ConversationFileAttachmentV1[];context:ConversationMediaPreviewContext;
}>) {
  const images: ConversationFileAttachmentV1[] = [];
  const documents: ConversationFileAttachmentV1[] = [];
  for (const file of files) {
    (conversationFilePresentation(file.file_ref.mime_type) === "image" ? images : documents).push(file);
  }
  return <>
    {images.length === 0 ? null : <div className="conversation-content-images" data-attachment-group="image">
      {images.map((file) => <ConversationContextFile key={file.file_ref.file_id} file={file} context={context} />)}
    </div>}
    {documents.length === 0 ? null : <div className="conversation-content-files" data-attachment-group="file">
      {documents.map((file) => <ConversationContextFile key={file.file_ref.file_id} file={file} context={context} />)}
    </div>}
  </>;
}

function ConversationContextFile({file,context}:Readonly<{file:ConversationFileAttachmentV1;context:ConversationMediaPreviewContext}>) {
  const previewPort=useMemo(() => createConversationFilePreviewPort(context,file),
    [context.workspace_id,context.scope,context.conversation_id,context.message_id,file]);
  return <ConversationFileCard displayName={file.display_name} sizeBytes={file.file_ref.byte_length}
    fileId={file.file_ref.file_id} mimeType={file.file_ref.mime_type} previewPort={previewPort}
    download={() => downloadConversationFile(context,{kind:"file",file_ref:file.file_ref})}/>;
}

export function ConversationFileDrafts({ files, disabled, onRemove }: Readonly<{
  files: readonly ConversationFileAttachmentV1[];
  disabled: boolean;
  onRemove: (fileId: string) => void;
}>) {
  return <ConversationDraftFiles disabled={disabled} onRemove={onRemove} files={files.map((file) => ({
    id: file.file_ref.file_id, displayName: file.display_name, sizeBytes: file.file_ref.byte_length,
  }))} />;
}

const localPreparedImagePreview={
  open:(media:ConversationContentAttachmentV1["media_ref"]) => beichenRuntime.openAttachmentPreview(`att_${media.media_id}`),
  release:(previewId:string) => beichenRuntime.releaseAttachmentPreview(previewId),
};
export function ConversationImageDrafts({attachments,disabled,onRemove}:Readonly<{
  attachments:readonly ConversationContentAttachmentV1[];disabled:boolean;onRemove:(mediaId:string)=>void;
}>) {
  return attachments.length === 0 ? null : <div className="conversation-module__image-drafts">
    {attachments.map((attachment) => <div key={attachment.media_ref.media_id}>
      <ConversationContentBody parts={[{kind:"attachment",part_id:attachment.media_ref.media_id,attachment}]} legacyText="" previewPort={localPreparedImagePreview}/>
      <button type="button" title="移除图片" aria-label={`移除${attachment.display_name}`} disabled={disabled} onClick={() => onRemove(attachment.media_ref.media_id)}><X size={14}/></button>
    </div>)}
  </div>;
}
