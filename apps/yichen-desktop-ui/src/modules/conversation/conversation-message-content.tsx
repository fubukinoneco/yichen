import { type ReactNode, useEffect, useMemo, useState } from "react";
import { Check, Copy, X } from "lucide-react";
import { ConversationContentBody, ConversationFileCard, conversationFilePresentation } from "../../ai/conversation-content.js";
import { ConversationMarkdown } from "../../ai/conversation-markdown.js";
import type { ConversationContentAttachmentV1, ConversationContentPartV1, ConversationContentV1 } from "../../platform/conversation-content.js";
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

type MessageSegment = Readonly<{
  content?: ConversationContentV1 | undefined;
  legacyText: string;
  conversationId: string;
  messageId: string;
  files?: readonly ConversationFileAttachmentV1[] | undefined;
  sourceReady?: boolean;
}>;

type MessageContext = Readonly<{
  workspaceId: string;
  scope: ConversationMediaPreviewContext["scope"];
  assistant?: boolean;
}>;

export function ConversationMessageContent(props: MessageContext & (MessageSegment | Readonly<{
  segments: readonly MessageSegment[];
  contentComplete: boolean;
}>)) {
  const { workspaceId, scope, assistant = false } = props;
  const segments = "segments" in props ? props.segments : [props];
  const complete = "segments" in props ? props.contentComplete : true;
  const blocks: ReactNode[] = [];
  let textRun: { key: string; text: string; complete: boolean } | undefined;
  const flushText = () => {
    if (textRun === undefined) return;
    const { key, text, complete: textComplete } = textRun;
    textRun = undefined;
    if (text !== "") blocks.push(<ConversationMarkdown key={key} text={text} shared={{
      complete: textComplete,
      ...(textComplete && assistant ? { expressionIdentity: key } : {}),
    }} />);
  };
  let priorConversation: string | undefined;
  for (const segment of segments) {
    const { conversationId, messageId, legacyText, files, sourceReady = true } = segment;
    const content = segment.content?.version === 1 ? segment.content : undefined;
    const textComplete = complete && (segment.content === undefined || content !== undefined);
    if (!textComplete || conversationId !== priorConversation) flushText();
    priorConversation = conversationId;

    const context = { workspace_id: workspaceId, scope, conversation_id: conversationId, message_id: messageId };
    const keyFor = (kind: string, partId?: string) => JSON.stringify([workspaceId, scope, conversationId, messageId, kind, partId]);
    const appendText = (text: string, partId?: string) => {
      textRun ??= { key: keyFor("text", partId), text: "", complete: textComplete };
      textRun.text += text;
    };
    const firstPart = content?.parts[0];
    const legacyFileProjection = files !== undefined && files.length > 0 &&
      content?.parts.length === 1 && firstPart?.kind === "text" &&
      firstPart.part_id === `legacy-${messageId}` && firstPart.text === legacyText;
    if (content === undefined || legacyFileProjection) {
      appendText(files === undefined ? legacyText : conversationFileMessageText(legacyText, files));
    } else {
      // Text can span transport rows. A media run stays bound to the original row.
      let attachments: AttachmentPart[] = [];
      const flushAttachments = () => {
        if (attachments.length === 0) return;
        blocks.push(<ConversationMessageMedia key={keyFor("media", attachments[0]?.part_id)}
          context={context} sourceReady={sourceReady} parts={attachments} />);
        attachments = [];
      };
      for (const part of content.parts) {
        if (part.kind === "text") {
          flushAttachments();
          appendText(part.text, part.part_id);
        } else {
          flushText();
          attachments.push(part);
        }
      }
      flushAttachments();
    }
    if (files !== undefined && files.length > 0) {
      flushText();
      blocks.push(<ConversationFileGroups key={keyFor("files")} files={files} context={context} sourceReady={sourceReady} />);
    }
    if (!textComplete) flushText();
  }
  flushText();
  return <>{blocks}</>;
}

type AttachmentPart = Extract<ConversationContentPartV1, { kind: "attachment" }>;

function ConversationMessageMedia({ context, sourceReady, parts }: Readonly<{
  context: ConversationMediaPreviewContext;
  sourceReady: boolean;
  parts: readonly AttachmentPart[];
}>) {
  const { workspace_id, scope, conversation_id, message_id } = context;
  const previewPort = useMemo(
    () => sourceReady && conversation_id !== ""
      ? createConversationMediaPreviewPort({ workspace_id, scope, conversation_id, message_id }) : undefined,
    [workspace_id, scope, conversation_id, message_id, sourceReady],
  );
  return <ConversationContentBody parts={parts} legacyText="" visibleMedia
    {...(previewPort === undefined ? {} : { previewPort })} />;
}

export function ConversationMessageCopy({ text, partial = false }: Readonly<{ text: string; partial?: boolean }>) {
  const [result, setResult] = useState<Readonly<{ text: string; copied: boolean }> | null>(null);
  const copied = result?.text === text ? result.copied : undefined;
  useEffect(() => {
    if (copied !== true) return;
    const timer = window.setTimeout(() => setResult(null), 1_600);
    return () => window.clearTimeout(timer);
  }, [copied, result]);
  const label = partial ? "复制已加载正文" : "复制消息原文";
  async function copy() {
    try {
      await navigator.clipboard.writeText(text);
      setResult({ text, copied: true });
    } catch {
      setResult({ text, copied: false });
    }
  }
  return text === "" ? null : <>
    {copied === false ? <small role="alert">复制失败</small> : null}
    <button type="button" aria-label={label} title={copied ? "已复制" : label} onClick={() => { void copy(); }}>
      {copied ? <Check size={13} aria-hidden="true" /> : <Copy size={13} aria-hidden="true" />}
    </button>
    <span className="visually-hidden" role="status">{copied === true ? "已复制" : ""}</span>
  </>;
}

function ConversationFileGroups({ files, context, sourceReady = true }: Readonly<{
  files: readonly ConversationFileAttachmentV1[];
  context: ConversationMediaPreviewContext;
  sourceReady?: boolean;
}>) {
  const available = sourceReady && context.scope !== "framework" && context.conversation_id !== "";
  return <div className="conversation-content-files" data-attachment-group="file">
    {files.map((file) => <ConversationContextFile key={file.file_ref.file_id}
      file={file} context={context} available={available} />)}
  </div>;
}

function ConversationContextFile({ file, context, available }: Readonly<{
  file: ConversationFileAttachmentV1;
  context: ConversationMediaPreviewContext;
  available: boolean;
}>) {
  const { workspace_id, scope, conversation_id, message_id } = context;
  const { version, file_id, sha256, byte_length, mime_type } = file.file_ref;
  const previewPort = useMemo(() => available && byte_length > 0 && conversationFilePresentation(mime_type) !== "file"
    ? createConversationFilePreviewPort({ workspace_id, scope, conversation_id, message_id },
      { version, file_id, sha256, byte_length, mime_type })
    : undefined, [workspace_id, scope, conversation_id, message_id, version, file_id, sha256, byte_length, mime_type, available]);
  return <ConversationFileCard displayName={file.display_name} sizeBytes={file.file_ref.byte_length}
    fileId={file.file_ref.file_id} mimeType={file.file_ref.mime_type}
    {...(previewPort === undefined ? {} : { previewPort })}
    {...(available ? { download: () => downloadConversationFile(context, { kind: "file", file_ref: file.file_ref }) } : {})} />;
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
