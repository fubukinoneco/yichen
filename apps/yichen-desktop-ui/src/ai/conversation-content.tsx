import { Download, File, FileAudio, FileImage, LoaderCircle, RefreshCw, X } from "lucide-react";
import { type ReactNode, useEffect, useMemo, useRef, useState } from "react";
import type { AttachmentPreview } from "../platform/beichen-runtime.js";
import {
  canonicalConversationJson,
  type ConversationContentAttachmentV1,
  type ConversationContentPartV1,
  type ConversationMediaRefV1,
} from "../platform/conversation-content.js";
import "./conversation-content.css";
import { DesktopRuntimeError } from "../platform/ipc-client.js";
import { AiAttachmentInlinePreview, type AttachmentPreviewPort } from "./ai-attachment-preview.js";
import type { AiConversationAttachment } from "./ai-floating-state.js";

export type ConversationMediaPreviewPort = Readonly<{
  open: (media: ConversationMediaRefV1) => Promise<AttachmentPreview>;
  release: (previewId: string) => Promise<void>;
  download?: (media: ConversationMediaRefV1) => Promise<unknown>;
}>;

type PreviewState =
  | Readonly<{ kind: "loading" | "failed" | "unavailable" }>
  | Readonly<{
      kind: "ready";
      preview: AttachmentPreview;
      mediaKey: string;
      port: ConversationMediaPreviewPort;
      onError: () => void;
    }>;

export function validConversationMediaPreview(
  value: unknown,
  media: ConversationMediaRefV1,
): value is AttachmentPreview {
  if (typeof value !== "object" || value === null || Array.isArray(value))
    return false;
  const preview = value as Record<string, unknown>;
  if (
    typeof preview.preview_id !== "string" ||
    !/^preview-[A-Za-z0-9_-]+$/u.test(preview.preview_id) ||
    typeof preview.url !== "string" ||
    preview.size_bytes !== media.byte_length ||
    preview.mime_type !== media.mime_type
  )
    return false;
  try {
    const url = new URL(preview.url);
    return (
      ((url.protocol === "yichen-attachment:" &&
        url.hostname === "localhost") ||
        (url.protocol === "http:" &&
          url.hostname === "yichen-attachment.localhost")) &&
      url.pathname === `/${preview.preview_id}` &&
      url.port === "" &&
      url.username === "" &&
      url.password === "" &&
      url.search === "" &&
      url.hash === ""
    );
  } catch {
    return false;
  }
}

export function ConversationContentBody({
  parts,
  legacyText,
  previewPort,
}: Readonly<{
  parts?: readonly ConversationContentPartV1[];
  legacyText: string;
  previewPort?: ConversationMediaPreviewPort;
  ordinaryAttachments?: "preview" | "download";
}>) {
  if (parts === undefined) return legacyText === "" ? null : <p>{legacyText}</p>;
  const text: ReactNode[] = [], images: ReactNode[] = [];
  for (const [index, part] of parts.entries()) {
    const key = `${index}:${part.part_id}`;
    if (part.kind === "text") text.push(<p key={key}>{part.text}</p>);
    else images.push(<ConversationContentImage
        key={key}
        attachment={part.attachment}
        {...(previewPort === undefined ? {} : { previewPort })}
      />);
  }
  return <>{text}{images.length === 0 ? null : <div className="conversation-content-images">{images}</div>}</>;
}

export function conversationFileSize(sizeBytes: number): string {
  if (sizeBytes < 1024) return `${sizeBytes} B`;
  if (sizeBytes < 1024 * 1024) return `${(sizeBytes / 1024).toFixed(1)} KB`;
  return `${(sizeBytes / (1024 * 1024)).toFixed(1)} MB`;
}

export function ConversationFileCard({
  displayName,
  sizeBytes,
  download,
  fileId = displayName,
  mimeType = "application/octet-stream",
  previewPort,
}: Readonly<{
  displayName: string;
  sizeBytes: number;
  download?: () => Promise<unknown>;
  fileId?: string;
  mimeType?: string;
  previewPort?: AttachmentPreviewPort;
}>) {
  const [details, setDetails] = useState(false);
  const mediaKind = conversationFilePresentation(mimeType);
  const attachment: AiConversationAttachment = {attachmentId:fileId,transferId:fileId,displayName,
    mediaKind,mimeType,sizeBytes,temporary:true,capabilities:previewPort === undefined || mediaKind === "file" ? [] : ["preview"]};
  return (
    <>
      <button type="button" className={mediaKind === "image" ? "conversation-content-file-image" : "conversation-content-file"}
        aria-label={`查看${displayName}`} title={displayName} onClick={() => setDetails(true)}>
        {mediaKind === "image" && previewPort !== undefined
          ? <AiAttachmentInlinePreview attachment={attachment} previewPort={previewPort} />
          : <>{mediaKind === "audio" ? <FileAudio size={18} aria-hidden="true" /> : <File size={18} aria-hidden="true" />}
            <span className="conversation-content-file__description"><strong>{displayName}</strong></span></>}
      </button>
      {details ? <ConversationAttachmentDetails displayName={displayName} sizeBytes={sizeBytes} mimeType={mimeType}
        {...(download === undefined ? {} : {save:download})} onClose={() => setDetails(false)}>
        {mediaKind === "file" || previewPort === undefined ? null : <AiAttachmentInlinePreview attachment={attachment} previewPort={previewPort} />}
      </ConversationAttachmentDetails> : null}
    </>
  );
}

export function conversationFilePresentation(mimeType: string): "image" | "audio" | "file" {
  if (["image/png","image/jpeg","image/webp","image/gif"].includes(mimeType)) return "image";
  if (["audio/mpeg","audio/wav","audio/x-wav","audio/ogg","audio/opus","audio/flac","audio/aac"].includes(mimeType)) return "audio";
  return "file";
}

export function ConversationNativeAttachment({attachment,save,onPlaybackStart,onPlaybackComplete}:Readonly<{
  attachment:AiConversationAttachment;save?:()=>Promise<unknown>;onPlaybackStart?:()=>void;onPlaybackComplete?:()=>void;
}>) {
  const [details,setDetails]=useState(false);
  const player=<AiAttachmentInlinePreview attachment={attachment}
    {...(onPlaybackStart === undefined ? {} : {onPlaybackStart})}
    {...(onPlaybackComplete === undefined ? {} : {onPlaybackComplete})}/>;
  return <article className="conversation-native-attachment" data-media-kind={attachment.mediaKind}
    onContextMenu={(event) => {event.preventDefault();setDetails(true);}}>
    {attachment.mediaKind === "audio" && !details ? <div className="conversation-native-attachment__audio">{player}</div> : null}
    <button type="button" className={attachment.mediaKind === "image" ? "conversation-content-file-image" : "conversation-content-file"}
      aria-label={`查看${attachment.displayName}`} title={attachment.displayName} onClick={() => setDetails(true)}>
      {attachment.mediaKind === "image" ? details ? null : player : <><File size={18} aria-hidden="true"/><span className="conversation-content-file__description"><strong>{attachment.displayName}</strong></span></>}
    </button>
    {details ? <ConversationAttachmentDetails displayName={attachment.displayName} sizeBytes={attachment.sizeBytes}
      mimeType={attachment.mimeType ?? "application/octet-stream"} {...(save === undefined ? {} : {save})} onClose={() => setDetails(false)}>
      {attachment.mediaKind === "file" ? null : player}
    </ConversationAttachmentDetails> : null}
  </article>;
}

function ConversationAttachmentDetails({displayName,sizeBytes,mimeType,save,onClose,children}: Readonly<{
  displayName:string;sizeBytes:number;mimeType:string;save?:()=>Promise<unknown>;onClose:()=>void;children:ReactNode;
}>) {
  const dialog=useRef<HTMLDialogElement>(null);
  const flight=useRef(false);
  const [state,setState]=useState<"idle"|"saving"|"failed"|"expired">("idle");
  useEffect(() => {const node=dialog.current;if (node === null) return;node.showModal();return () => node.close();},[]);
  return <dialog ref={dialog} className="conversation-attachment-details" onClose={onClose} aria-label="附件详情">
    <header><h3>{displayName}</h3><button type="button" aria-label="关闭附件详情" title="关闭" onClick={() => dialog.current?.close()}><X size={18}/></button></header>
    <div className="conversation-attachment-details__preview">{children}</div>
    <dl><dt>类型</dt><dd>{mimeType}</dd><dt>大小</dt><dd>{conversationFileSize(sizeBytes)}</dd></dl>
    <footer>{state === "failed" || state === "expired" ? <span role="status">{state === "expired" ? "文件已清理" : "保存结果未确认，请先核对目标位置"}</span> : null}
      <button type="button" aria-label={`另存为${displayName}`} title="另存为" disabled={save === undefined || state === "saving" || state === "expired"}
        onClick={async () => {if (save === undefined || flight.current) return;flight.current=true;setState("saving");
          try {await save();setState("idle");} catch (cause) {setState(cause instanceof DesktopRuntimeError && cause.code === "conversation.file_not_found" ? "expired" : "failed");}
          finally {flight.current=false;}}}>
        {state === "saving" ? <LoaderCircle className="spin" size={16}/> : <Download size={16}/>}<span>另存为</span>
      </button></footer>
  </dialog>;
}

function ConversationContentImage({
  attachment,
  previewPort,
}: Readonly<{
  attachment: ConversationContentAttachmentV1;
  previewPort?: ConversationMediaPreviewPort;
}>) {
  const [state, setState] = useState<PreviewState>({ kind: "loading" });
  const [attempt, setAttempt] = useState(0);
  const [details, setDetails] = useState(false);
  const mediaKey = canonicalConversationJson(attachment.media_ref);
  const media = useMemo(
    () => JSON.parse(mediaKey) as ConversationMediaRefV1,
    [mediaKey],
  );
  useEffect(() => {
    if (previewPort === undefined) {
      setState({ kind: "unavailable" });
      return;
    }
    const port = previewPort;
    let disposed = false;
    let lease: string | null = null;
    const release = () => {
      if (lease === null) return;
      const previewId = lease;
      lease = null;
      void port.release(previewId).catch(() => undefined);
    };
    setState({ kind: "loading" });
    void port
      .open(media)
      .then((preview) => {
        lease = preview.preview_id;
        if (disposed || !validConversationMediaPreview(preview, media)) {
          release();
          if (!disposed) setState({ kind: "failed" });
          return;
        }
        const ready: PreviewState = {
          kind: "ready",
          preview,
          mediaKey,
          port,
          onError: () => {
            if (disposed || lease === null) return;
            release();
            setState((current) => current === ready ? { kind: "failed" } : current);
          },
        };
        setState(ready);
      })
      .catch(() => {
        release();
        if (!disposed) setState({ kind: "failed" });
      });
    return () => {
      disposed = true;
      release();
    };
  }, [media, mediaKey, previewPort, attempt]);
  const scale = Math.min(1, 280 / media.width, 240 / media.height);
  const ready =
    state.kind === "ready" &&
    state.mediaKey === mediaKey &&
    state.port === previewPort
      ? state
      : null;
  const displayState =
    state.kind === "ready" && ready === null ? "loading" : state.kind;
  return (
    <figure className="conversation-content-image" aria-label={attachment.display_name}>
      <div
        className="conversation-content-image__media"
        style={{
          width: media.width * scale,
          aspectRatio: `${media.width} / ${media.height}`,
        }}
        data-state={displayState}
        aria-busy={displayState === "loading"}
      >
        {ready !== null ? (
          <button type="button" className="conversation-content-image__open" aria-label={`查看${attachment.display_name}`} title="查看图片" onClick={() => setDetails(true)}><img
            key={ready.preview.preview_id}
            src={ready.preview.url}
            alt={attachment.display_name}
            width={media.width}
            height={media.height}
            loading="lazy"
            draggable={false}
            onError={ready.onError}
          /></button>
        ) : (
          <>
            <button type="button" className="conversation-content-image__open" aria-label={`查看${attachment.display_name}`} title="查看图片"
              onClick={() => setDetails(true)}><FileImage size={24} aria-hidden="true" /></button>
            {displayState === "failed" ? (
              <button
                type="button"
                aria-label="重试读取图片"
                title="重试读取图片"
                onClick={() => setAttempt((value) => value + 1)}
              >
                <RefreshCw size={16} aria-hidden="true" />
              </button>
            ) : null}
          </>
        )}
      </div>
      {details ? <ConversationAttachmentDetails displayName={attachment.display_name} sizeBytes={media.byte_length} mimeType={media.mime_type}
        {...(previewPort?.download === undefined ? {} : {save:() => previewPort.download!(media)})} onClose={() => setDetails(false)}>
        {ready === null ? <p role="status">图片暂不可用</p> : <img src={ready.preview.url} alt={attachment.display_name} draggable={false}/>}
      </ConversationAttachmentDetails> : null}
      {displayState === "failed" || displayState === "unavailable" ? (
        <span className="conversation-content-image__status" role="status">
          图片暂不可用
        </span>
      ) : null}
    </figure>
  );
}
