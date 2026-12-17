import { Download, ExternalLink, Eye, FileImage, LoaderCircle, Play, RefreshCw, X, ZoomIn } from "lucide-react";
import { type ReactNode, useContext, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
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
import { ConversationDeliveryCard, conversationFileSize, preferAssociatedApplication } from "./conversation-delivery-card.js";
import { ConversationMarkdown, type ConversationCitationProjection } from "./conversation-markdown.js";
import { ConversationFileTarget, ConversationTargets, isConversationTextAttachment } from "./conversation-targets.js";
import type { NativeAttachmentTarget } from "../platform/conversation-desktop-targets.js";
import { conversationPreviewLeaseId, validBoundConversationPreview } from "../platform/conversation-media-runtime.js";
import { conversationPreviewAnchorShown, queueConversationImagePreview, useConversationPreviewVisibility } from "./conversation-preview-visibility.js";

export { conversationFileSize } from "./conversation-delivery-card.js";

export type ConversationMediaPreviewPort = Readonly<{
  open: (media: ConversationMediaRefV1) => Promise<AttachmentPreview>;
  release: (previewId: string) => Promise<void>;
  download?: (media: ConversationMediaRefV1) => Promise<unknown>;
}>;

type ImagePreviewPort = Readonly<{
  open: () => Promise<AttachmentPreview>;
  release: (previewId: string) => Promise<void>;
}>;
type ImagePreviewRequest = Readonly<{ port: ImagePreviewPort; sizeBytes: number; mimeType: string }>;
type PreviewState =
  | Readonly<{ kind: "failed"; request: ImagePreviewRequest }>
  | Readonly<{
      kind: "ready";
      preview: AttachmentPreview;
      request: ImagePreviewRequest;
      onError: () => void;
    }>;

export { validBoundConversationPreview as validConversationMediaPreview };

export function ConversationContentBody({
  parts,
  legacyText,
  previewPort,
  visibleMedia = false,
  assistant = false,
  citations,
  expression,
}: Readonly<{
  parts?: readonly ConversationContentPartV1[];
  legacyText: string;
  previewPort?: ConversationMediaPreviewPort;
  visibleMedia?: boolean;
  assistant?: boolean;
  citations?: ConversationCitationProjection | undefined;
  expression?: import("./expression/document.js").ExpressionScope | undefined;
}>) {
  const renderText = (text: string, key?: string, verified?: ConversationCitationProjection) => assistant
    ? <ConversationMarkdown key={key} text={text} citations={verified} expression={expression} />
    : <ConversationMarkdown key={key} text={text} linkTargets shared={{ complete: true }} />;
  if (parts === undefined) return legacyText === "" ? null : renderText(legacyText, undefined, citations);
  const blocks: ReactNode[] = [];
  let kind: "text" | "image" | undefined;
  let key: string | undefined;
  let text = "";
  let attachments: ReactNode[] = [];
  const flush = () => {
    if (kind === "text") blocks.push(renderText(text, key));
    else if (kind === "image") blocks.push(<div key={key} className="conversation-content-images">{attachments}</div>);
    text = "";
    attachments = [];
  };
  for (const part of parts) {
    const next = part.kind === "text" ? "text" : "image";
    if (kind !== next) {
      flush();
      kind = next;
      key = part.part_id;
    }
    if (part.kind === "text") {
      // Transport text boundaries inside one run must not split a Markdown block.
      text += part.text;
    } else {
      attachments.push(<ConversationContentImage key={part.part_id} attachment={part.attachment} visibleMedia={visibleMedia}
        {...(previewPort === undefined ? {} : { previewPort })} />);
    }
  }
  flush();
  return <>{blocks}</>;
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
  const [opened, setOpened] = useState<{ port: AttachmentPreviewPort | undefined } | null>(null);
  const details = opened !== null && opened.port === previewPort;
  const anchor = useRef<HTMLDivElement>(null);
  const mediaKind = conversationFilePresentation(mimeType);
  const imagePort = useMemo(() => previewPort === undefined || sizeBytes === 0 ? undefined : {
    open: () => previewPort.openAttachmentPreview(fileId),
    release: (id: string) => previewPort.releaseAttachmentPreview(id),
  }, [fileId, previewPort, sizeBytes]);
  const playback = (mediaKind === "audio" || mediaKind === "video") && previewPort !== undefined && sizeBytes > 0;
  const { visibility } = useConversationPreviewVisibility(anchor, details && playback);
  useLayoutEffect(() => { setOpened(null); }, [previewPort]);
  if (mediaKind === "image") return <ConversationImagePreview displayName={displayName}
    sizeBytes={sizeBytes} mimeType={mimeType} port={imagePort} save={download} visibleMedia />;
  const attachment: AiConversationAttachment = {attachmentId:fileId,transferId:fileId,displayName,
    mediaKind,mimeType,sizeBytes,temporary:true,capabilities:playback ? ["preview"] : []};
  const showDetails = () => setOpened({ port: previewPort });
  return (
    <div ref={anchor}>
      <ConversationFileTarget name={displayName} save={download} preview={showDetails} previewLabel={playback ? "打开播放器" : "附件详情"}>
        <ConversationDeliveryCard displayName={displayName} sizeBytes={sizeBytes} mimeType={mimeType}
          actionIcon={playback ? Play : Eye} onOpen={showDetails} />
      </ConversationFileTarget>
      {details ? <ConversationAttachmentDetails displayName={displayName} sizeBytes={sizeBytes} mimeType={mimeType}
        {...(download === undefined ? {} : {save:download})} onClose={() => setOpened(null)}>
        {playback && visibility.shown ? <AiAttachmentInlinePreview attachment={attachment} previewPort={previewPort} /> : null}
      </ConversationAttachmentDetails> : null}
    </div>
  );
}

export function conversationFilePresentation(mimeType: string): "image" | "audio" | "video" | "file" {
  if (["image/png","image/jpeg","image/webp","image/gif"].includes(mimeType)) return "image";
  if (["audio/mpeg","audio/wav","audio/x-wav","audio/ogg","audio/opus","audio/flac","audio/aac"].includes(mimeType)) return "audio";
  if (mimeType === "video/mp4" || mimeType === "video/webm") return "video";
  return "file";
}

export function ConversationNativeAttachment({attachment,target,save,previewPort,onPlaybackStart,onPlaybackComplete}:Readonly<{
  attachment:AiConversationAttachment;save?:()=>Promise<unknown>;onPlaybackStart?:()=>void;onPlaybackComplete?:()=>void;
  target?: NativeAttachmentTarget;
  previewPort?: AttachmentPreviewPort;
}>) {
  const [details,setDetails]=useState(false);
  const actions = useContext(ConversationTargets);
  const canSave = attachment.capabilities.includes("save_as");
  const fileAction = canSave ? actions?.fileAction : undefined;
  const desktopTarget = fileAction === undefined ? undefined : target;
  const saveAs = canSave ? save : undefined;
  const opening = useRef(false);
  const [openFailed, setOpenFailed] = useState(false);
  if (attachment.mediaKind === "image") return <ConversationAttachmentImage native attachment={attachment}
    target={desktopTarget} save={saveAs} {...(previewPort === undefined ? {} : { previewPort })} />;
  const player=<AiAttachmentInlinePreview attachment={attachment}
    {...(previewPort === undefined ? {} : {previewPort})}
    {...(onPlaybackStart === undefined ? {} : {onPlaybackStart})}
    {...(onPlaybackComplete === undefined ? {} : {onPlaybackComplete})}/>;
  const openAttachment = attachment.mediaKind === "file" && target !== undefined &&
    isConversationTextAttachment(attachment.displayName, attachment.mimeType) ? actions?.openAttachment : undefined;
  const preview = () => {
    setOpenFailed(false);
    if (openAttachment !== undefined && target !== undefined) openAttachment(target, saveAs);
    else setDetails(true);
  };
  const openAssociated = fileAction !== undefined && desktopTarget !== undefined && preferAssociatedApplication(attachment.displayName)
    ? async () => {
      if (opening.current) return;
      opening.current = true;
      setOpenFailed(false);
      try { await fileAction(desktopTarget, "open"); }
      catch { setOpenFailed(true); setDetails(true); }
      finally { opening.current = false; }
    } : undefined;
  const previewable = openAttachment !== undefined || attachment.capabilities.includes("preview") && attachment.mediaKind !== "file";
  return <>
    <ConversationFileTarget attachment={desktopTarget} name={attachment.displayName} save={saveAs}
      preview={preview} previewLabel={previewable ? "预览" : "附件详情"}>
      <article className="conversation-native-attachment" data-media-kind={attachment.mediaKind}>
        {attachment.mediaKind === "audio" && !details ? <div className="conversation-native-attachment__audio">{player}</div> : null}
        <ConversationDeliveryCard displayName={attachment.displayName} sizeBytes={attachment.sizeBytes}
          {...(attachment.mimeType == null ? {} : { mimeType: attachment.mimeType })}
          {...(openAssociated === undefined ? { actionIcon: Eye, onOpen: preview } : {
            actionIcon: ExternalLink, actionLabel: `打开${attachment.displayName}`, onOpen: () => void openAssociated(),
          })} />
      </article>
    </ConversationFileTarget>
    {details ? <ConversationAttachmentDetails displayName={attachment.displayName} sizeBytes={attachment.sizeBytes}
      mimeType={attachment.mimeType ?? "application/octet-stream"} {...(saveAs === undefined ? {} : {save:saveAs})} onClose={() => setDetails(false)}>
      {openFailed ? <p role="status">无法用系统默认应用打开此文件。</p> : attachment.mediaKind === "file" ? null : player}
    </ConversationAttachmentDetails> : null}
  </>;
}

function ConversationAttachmentImage({ attachment, previewPort, save, target, native = false }: Readonly<{
  attachment: AiConversationAttachment;
  previewPort?: AttachmentPreviewPort;
  save?: (() => Promise<unknown>) | undefined;
  target?: NativeAttachmentTarget | undefined;
  native?: boolean;
}>) {
  const [details, setDetails] = useState(false);
  const { attachmentId, displayName, mimeType, sizeBytes } = attachment;
  const showDetails = () => setDetails(true);
  return <AiAttachmentInlinePreview key={attachmentId} attachment={attachment}
    {...(previewPort === undefined ? {} : { previewPort })}
    renderImage={(image, status) => {
      const button = <button type="button" className="conversation-content-file-image" data-state={status}
        aria-label={`查看${displayName}`} title={displayName} aria-busy={status === "loading"} onClick={showDetails}>
        {image ?? <FileImage size={24} aria-hidden="true" />}
        {status === "ready" ? <ImageZoomMark /> : null}
      </button>;
      return <>
        <ConversationFileTarget attachment={target} name={displayName} save={save} preview={showDetails}>
          {native ? <article className="conversation-native-attachment" data-media-kind="image">{button}</article> : button}
        </ConversationFileTarget>
        {details ? <ConversationAttachmentDetails displayName={displayName} sizeBytes={sizeBytes}
          mimeType={mimeType ?? "application/octet-stream"} {...(save === undefined ? {} : { save })} onClose={() => setDetails(false)}>
          {image ?? <p role="status">{status === "loading" ? "正在读取图片" : "图片暂不可用"}</p>}
        </ConversationAttachmentDetails> : null}
      </>;
    }} />;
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
  visibleMedia = false,
}: Readonly<{
  attachment: ConversationContentAttachmentV1;
  previewPort?: ConversationMediaPreviewPort;
  visibleMedia?: boolean;
}>) {
  const mediaKey = canonicalConversationJson(attachment.media_ref);
  const media = useMemo(() => JSON.parse(mediaKey) as ConversationMediaRefV1, [mediaKey]);
  const port = useMemo(() => previewPort === undefined ? undefined : {
    open: () => previewPort.open(media),
    release: (id: string) => previewPort.release(id),
  }, [media, previewPort]);
  const download = previewPort?.download;
  return <ConversationImagePreview displayName={attachment.display_name} sizeBytes={media.byte_length} mimeType={media.mime_type}
    dimensions={media} port={port} visibleMedia={visibleMedia} save={download === undefined ? undefined : () => download(media)} />;
}

function ConversationImagePreview({ displayName, sizeBytes, mimeType, dimensions, port, visibleMedia, save }: Readonly<{
  displayName: string;
  sizeBytes: number;
  mimeType: string;
  dimensions?: Readonly<{ width: number; height: number }>;
  port: ImagePreviewPort | undefined;
  visibleMedia: boolean;
  save: (() => Promise<unknown>) | undefined;
}>) {
  const anchor = useRef<HTMLElement>(null);
  const [state, setState] = useState<PreviewState | null>(null);
  const [attempt, setAttempt] = useState(0);
  const [opened, setOpened] = useState<{ port: ImagePreviewPort | undefined } | null>(null);
  const details = opened !== null && opened.port === port;
  const explicitOpen = useRef(false);
  const { visibility, live } = useConversationPreviewVisibility(anchor, visibleMedia && port !== undefined);
  const eligible = !visibleMedia || (visibility.shown && (visibility.intersecting || details));
  const request = useMemo(() => eligible && port !== undefined ? { port, sizeBytes, mimeType } : null,
    [eligible, port, sizeBytes, mimeType, attempt]);
  useLayoutEffect(() => { explicitOpen.current = details; }, [details]);
  useLayoutEffect(() => { setOpened(null); }, [port]);
  useEffect(() => {
    if (request === null) {
      setState(null);
      return;
    }
    let disposed = false;
    let lease: string | null = null;
    const current = () => !disposed && (!visibleMedia ||
      conversationPreviewAnchorShown(anchor.current) && (live.current.intersecting || explicitOpen.current));
    const release = () => {
      if (lease === null) return;
      const previewId = lease;
      lease = null;
      void request.port.release(previewId).catch(() => undefined);
    };
    const fail = () => {
      if (current()) setState({ kind: "failed", request });
    };
    const read = async () => {
      if (!current()) return;
      try {
        const preview = await request.port.open();
        lease = conversationPreviewLeaseId(preview);
        if (!current() || !validBoundConversationPreview(preview, { byte_length: request.sizeBytes, mime_type: request.mimeType })) {
          release();
          fail();
          return;
        }
        const ready: PreviewState = {
          kind: "ready",
          preview,
          request,
          onError: () => {
            if (disposed || lease === null) return;
            release();
            setState((latest) => latest === ready ? { kind: "failed", request } : latest);
          },
        };
        setState(ready);
      } catch {
        release();
        fail();
      }
    };
    const unqueue = visibleMedia ? queueConversationImagePreview(read) : undefined;
    if (!visibleMedia) void read();
    return () => {
      disposed = true;
      unqueue?.();
      release();
    };
  }, [request, visibleMedia, live]);
  const current = request !== null && state?.request === request ? state : null;
  const ready = current?.kind === "ready" ? current : null;
  const displayState = current?.kind ?? (request !== null ? "loading" : port === undefined ? "unavailable" : "idle");
  const view = () => setOpened({ port });
  const retry = () => setAttempt((value) => value + 1);
  const { width, height } = dimensions ?? { width: 240, height: 180 };
  const scale = Math.min(1, 280 / width, 240 / height);
  const unavailable = displayState === "failed" || displayState === "unavailable";
  const fallbackCard = visibleMedia && unavailable;
  const detailImage = ready === null ? null : <img key={ready.preview.preview_id} src={ready.preview.url}
    alt={displayName} draggable={false} onError={ready.onError} />;
  return (
    <figure ref={anchor} className="conversation-content-image" aria-label={displayName}>
      <ConversationFileTarget name={displayName} preview={view} previewLabel={visibleMedia ? "查看原图" : "预览"} save={save}>
        {fallbackCard ? <ConversationDeliveryCard displayName={displayName} sizeBytes={sizeBytes} mimeType={mimeType}
          actionIcon={Eye} onOpen={view} /> :
          <div className="conversation-content-image__media" style={{ width: width * scale, aspectRatio: `${width} / ${height}` }}
            data-state={displayState} aria-busy={displayState === "loading"}>
            <button type="button" className="conversation-content-image__open" aria-label={`查看${displayName}`}
              title={visibleMedia ? "查看原图" : "查看图片"} onClick={view}>
              {ready === null ? <FileImage size={24} aria-hidden="true" /> : <>
                <img key={ready.preview.preview_id} src={ready.preview.url} alt={displayName}
                  width={dimensions?.width} height={dimensions?.height} loading={visibleMedia ? "eager" : "lazy"}
                  draggable={false} onError={ready.onError} />
                <ImageZoomMark />
              </>}
            </button>
            {displayState === "failed" ? <button type="button" aria-label="重试读取图片" title="重试读取图片"
              onClick={retry}><RefreshCw size={16} aria-hidden="true" /></button> : null}
          </div>}
      </ConversationFileTarget>
      {details ? <ConversationAttachmentDetails displayName={displayName} sizeBytes={sizeBytes} mimeType={mimeType}
        {...(save === undefined ? {} : {save})} onClose={() => setOpened(null)}>
        {detailImage ?? (displayState === "loading" || displayState === "idle" ? <p role="status">正在读取图片</p> : <>
          <p role="status">图片暂不可用</p>
          {visibleMedia && displayState === "failed" ? <button type="button" title="重试读取图片" aria-label="重试读取图片"
            onClick={retry}><RefreshCw size={16} aria-hidden="true" /></button> : null}
        </>)}
      </ConversationAttachmentDetails> : null}
      {unavailable ? <span className="conversation-content-image__status" role="status">图片暂不可用</span> : null}
    </figure>
  );
}
