import { Download, FileImage, LoaderCircle, RefreshCw, X, ZoomIn } from "lucide-react";
import { type ReactNode, useContext, useEffect, useMemo, useRef, useState } from "react";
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
import { ConversationDeliveryCard, conversationFileSize } from "./conversation-delivery-card.js";
import { ConversationFileTarget, ConversationTargets, ConversationText, isConversationTextAttachment } from "./conversation-targets.js";
import type { NativeAttachmentTarget } from "../platform/conversation-desktop-targets.js";

export { conversationFileSize } from "./conversation-delivery-card.js";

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
  if (parts === undefined) return legacyText === "" ? null : <p><ConversationText text={legacyText} /></p>;
  const text: ReactNode[] = [], images: ReactNode[] = [];
  for (const [index, part] of parts.entries()) {
    const key = `${index}:${part.part_id}`;
    if (part.kind === "text") text.push(<p key={key}><ConversationText text={part.text} /></p>);
    else images.push(<ConversationContentImage
        key={key}
        attachment={part.attachment}
        {...(previewPort === undefined ? {} : { previewPort })}
      />);
  }
  return <>{text}{images.length === 0 ? null : <div className="conversation-content-images">{images}</div>}</>;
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
  if (mediaKind === "image" && previewPort !== undefined) return <ConversationAttachmentImage
    attachment={attachment} previewPort={previewPort} {...(download === undefined ? {} : { save: download })} />;
  return (
    <>
      <ConversationDeliveryCard displayName={displayName} sizeBytes={sizeBytes} mimeType={mimeType} onOpen={() => setDetails(true)} />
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

export function ConversationNativeAttachment({attachment,target,save,previewPort,onPlaybackStart,onPlaybackComplete}:Readonly<{
  attachment:AiConversationAttachment;save?:()=>Promise<unknown>;onPlaybackStart?:()=>void;onPlaybackComplete?:()=>void;
  target?: NativeAttachmentTarget;
  previewPort?: AttachmentPreviewPort;
}>) {
  const [details,setDetails]=useState(false);
  const actions = useContext(ConversationTargets);
  const localFile = target !== undefined && attachment.capabilities.includes("save_as") && actions?.fileAction !== undefined;
  const wrap = (node: ReactNode) => !localFile ? node : <ConversationFileTarget attachment={target} name={attachment.displayName}>
    {node}
  </ConversationFileTarget>;
  if (attachment.mediaKind === "image") return wrap(<article className="conversation-native-attachment" data-media-kind="image">
    <ConversationAttachmentImage attachment={attachment} contextDetails={!localFile}
      {...(save === undefined ? {} : { save })} {...(previewPort === undefined ? {} : { previewPort })} />
  </article>);
  const player=<AiAttachmentInlinePreview attachment={attachment}
    {...(previewPort === undefined ? {} : {previewPort})}
    {...(onPlaybackStart === undefined ? {} : {onPlaybackStart})}
    {...(onPlaybackComplete === undefined ? {} : {onPlaybackComplete})}/>;
  const openAttachment = attachment.mediaKind === "file" && target !== undefined &&
    isConversationTextAttachment(attachment.displayName, attachment.mimeType) ? actions?.openAttachment : undefined;
  return wrap(<article className="conversation-native-attachment" data-media-kind={attachment.mediaKind}
    onContextMenu={localFile ? undefined : (event) => {event.preventDefault();setDetails(true);}}>
    {attachment.mediaKind === "audio" && !details ? <div className="conversation-native-attachment__audio">{player}</div> : null}
    <ConversationDeliveryCard displayName={attachment.displayName} sizeBytes={attachment.sizeBytes}
      {...(attachment.mimeType == null ? {} : { mimeType: attachment.mimeType })} onOpen={() => {
        if (openAttachment !== undefined && target !== undefined) openAttachment(target, save);
        else setDetails(true);
      }} />
    {details ? <ConversationAttachmentDetails displayName={attachment.displayName} sizeBytes={attachment.sizeBytes}
      mimeType={attachment.mimeType ?? "application/octet-stream"} {...(save === undefined ? {} : {save})} onClose={() => setDetails(false)}>
      {attachment.mediaKind === "file" ? null : player}
    </ConversationAttachmentDetails> : null}
  </article>);
}

function ConversationAttachmentImage({ attachment, previewPort, save, contextDetails = true }: Readonly<{
  attachment: AiConversationAttachment;
  previewPort?: AttachmentPreviewPort;
  save?: () => Promise<unknown>;
  contextDetails?: boolean;
}>) {
  const [details, setDetails] = useState(false);
  const { attachmentId, displayName, mimeType, sizeBytes } = attachment;
  return <AiAttachmentInlinePreview key={attachmentId} attachment={attachment}
    {...(previewPort === undefined ? {} : { previewPort })}
    renderImage={(image, status) => <>
      <button type="button" className="conversation-content-file-image" data-state={status}
        aria-label={`查看${displayName}`} title={displayName} aria-busy={status === "loading"}
        onContextMenu={contextDetails ? (event) => { event.preventDefault(); setDetails(true); } : undefined} onClick={() => setDetails(true)}>
        {image ?? <FileImage size={24} aria-hidden="true" />}
        {status === "ready" ? <ImageZoomMark /> : null}
      </button>
      {details ? <ConversationAttachmentDetails displayName={displayName} sizeBytes={sizeBytes}
        mimeType={mimeType ?? "application/octet-stream"} {...(save === undefined ? {} : { save })} onClose={() => setDetails(false)}>
        {image ?? <p role="status">{status === "loading" ? "正在读取图片" : "图片暂不可用"}</p>}
      </ConversationAttachmentDetails> : null}
    </>} />;
}

function ImageZoomMark() {
  return <span className="conversation-content-image__zoom" aria-hidden="true"><ZoomIn size={15} /></span>;
}

function ConversationAttachmentDetails({displayName,sizeBytes,mimeType,save,onClose,children}: Readonly<{
  displayName:string;sizeBytes:number;mimeType:string;save?:()=>Promise<unknown>;onClose:()=>void;children:ReactNode;
}>) {
  const dialog=useRef<HTMLDialogElement>(null);
  const flight=useRef(false);
  const [state,setState]=useState<"idle"|"saving"|"failed"|"expired">("idle");
  const hasPreview = children != null;
  useEffect(() => {const node=dialog.current;if (node === null) return;node.showModal();return () => node.close();},[]);
  return <dialog ref={dialog} className="conversation-attachment-details" data-preview={hasPreview} aria-label="附件详情"
    onClose={(event) => { if (!event.currentTarget.open) onClose(); }}>
    <header><h3>{displayName}</h3><button type="button" aria-label="关闭附件详情" title="关闭" onClick={() => dialog.current?.close()}><X size={18}/></button></header>
    {hasPreview ? <div className="conversation-attachment-details__preview">{children}</div> : null}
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
          /><ImageZoomMark /></button>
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
        {ready === null ? <p role="status">图片暂不可用</p> : <img src={ready.preview.url} alt={attachment.display_name}
          draggable={false} onError={ready.onError}/>}
      </ConversationAttachmentDetails> : null}
      {displayState === "failed" || displayState === "unavailable" ? (
        <span className="conversation-content-image__status" role="status">
          图片暂不可用
        </span>
      ) : null}
    </figure>
  );
}
