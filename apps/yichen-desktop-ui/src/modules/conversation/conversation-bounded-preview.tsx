import { JPG } from "image-size/dist/types/jpg.js";
import { PNG } from "image-size/dist/types/png.js";
import { useEffect, useState } from "react";
import { ConversationText } from "../../ai/conversation-targets.js";
import type { ConversationPreviewBytes } from "../../platform/interactive-attachment-runtime.js";
import { interactiveErrorCode } from "./interactive-session-state.js";

type VisualKind = "image" | "audio" | "video";
type VisualAsset<T> = { [Kind in VisualKind]: Readonly<{ kind: Kind } & T> }[VisualKind];
type LongImage = Readonly<{ kind: "long-image"; width: number; height: number }>;
type Content = Readonly<{ kind: "text"; text: string; truncated: boolean }>
  | VisualAsset<{ mime: string }>
  | (LongImage & Readonly<{ mime?: string }>)
  | Readonly<{ kind: "unsupported" }>;
type Preview = Exclude<Content, { kind: VisualKind | "long-image" }> |
  VisualAsset<{ url: string }> | (LongImage & Readonly<{ url?: string }>) | Readonly<{ kind: "error"; code: string }>;
type Read = (signal: AbortSignal) => Promise<ConversationPreviewBytes>;

const rasterEdgeLimit = 4096;
const longImageHeightLimit = 16_384;
const rasterPixelLimit = 8_000_000;
const inlineMediaTypes = new Map([
  ["png", "image/png"], ["jpg", "image/jpeg"], ["jpeg", "image/jpeg"],
  ["wav", "audio/wav"], ["flac", "audio/flac"], ["mp3", "audio/mpeg"], ["m4a", "audio/mp4"],
  ["ogg", "audio/ogg"], ["oga", "audio/ogg"], ["opus", "audio/ogg"],
  ["mp4", "video/mp4"], ["m4v", "video/mp4"], ["webm", "video/webm"], ["ogv", "video/ogg"],
]);

export function conversationInlineMediaType(name: string): string | undefined {
  return inlineMediaTypes.get(/\.([a-z0-9]+)$/iu.exec(name)?.[1]?.toLowerCase() ?? "");
}

export function isConversationLongImage(width: number, height: number): boolean {
  return height > width && (height > rasterEdgeLimit || width * height > rasterPixelLimit);
}

function canRenderLongImage({ width, height }: LongImage) {
  return width <= rasterEdgeLimit && height <= longImageHeightLimit && width * height <= rasterPixelLimit;
}

function imageSignature(bytes: Uint8Array): "png" | "jpg" | null {
  return [137, 80, 78, 71, 13, 10, 26, 10].every((value, index) => bytes[index] === value) ? "png"
    : bytes[0] === 255 && bytes[1] === 216 && bytes[2] === 255 ? "jpg" : null;
}

function mediaSignature(bytes: Uint8Array, name: string): Readonly<{ kind: "audio" | "video"; mime: string }> | null {
  const matches = (value: string, offset = 0) => [...value].every((character, index) => bytes[index + offset] === character.charCodeAt(0));
  if (matches("RIFF") && matches("WAVE", 8)) return { kind: "audio", mime: "audio/wav" };
  if (matches("fLaC")) return { kind: "audio", mime: "audio/flac" };
  if (bytes.length >= 10 && (matches("ID3") && bytes[3]! >= 2 && bytes[3]! <= 4 ||
      bytes[0] === 255 && (bytes[1]! & 0xe0) === 0xe0 && (bytes[1]! & 0x18) !== 0x08 &&
      (bytes[1]! & 0x06) !== 0 && (bytes[2]! & 0xf0) !== 0xf0 && (bytes[2]! & 0x0c) !== 0x0c)) {
    return { kind: "audio", mime: "audio/mpeg" };
  }
  if (bytes.length >= 28 && matches("OggS") && bytes[4] === 0) {
    const packet = 27 + bytes[26]!;
    if (matches("OpusHead", packet) || matches("\x01vorbis", packet)) return { kind: "audio", mime: "audio/ogg" };
    if (matches("\x80theora", packet)) return { kind: "video", mime: "video/ogg" };
  }
  if (bytes.length >= 16 && matches("ftyp", 4)) {
    if (matches("M4A ", 8) || /\.m4a$/iu.test(name)) return { kind: "audio", mime: "audio/mp4" };
    if (["isom", "iso2", "mp41", "mp42", "avc1", "M4V "].some((brand) => matches(brand, 8))) {
      return { kind: "video", mime: "video/mp4" };
    }
  }
  if (bytes[0] === 0x1a && bytes[1] === 0x45 && bytes[2] === 0xdf && bytes[3] === 0xa3) {
    for (let offset = 4; offset < Math.min(bytes.length - 6, 72); offset++) {
      if (bytes[offset] === 0x42 && bytes[offset + 1] === 0x82 && bytes[offset + 2] === 0x84 && matches("webm", offset + 3)) {
        return /\.weba$/iu.test(name) ? { kind: "audio", mime: "audio/webm" } : { kind: "video", mime: "video/webm" };
      }
    }
  }
  return null;
}

function staticPng(bytes: Uint8Array): boolean {
  const data = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  let offset = 8;
  while (offset + 12 <= bytes.length) {
    const size = data.getUint32(offset);
    const kind = data.getUint32(offset + 4);
    if (size > bytes.length - offset - 12 || kind === 0x6163544c) return false;
    offset += size + 12;
    if (kind === 0x49454e44) return size === 0 && offset === bytes.length;
  }
  return false;
}

export function classifyConversationPreview({ bytes, truncated }: ConversationPreviewBytes, name = ""): Content {
  const image = imageSignature(bytes);
  if (image !== null) {
    try {
      const png = image === "png";
      const parser = png ? PNG : JPG;
      if (!parser.validate(bytes)) return { kind: "unsupported" };
      const { width, height } = parser.calculate(bytes);
      if (width === undefined || height === undefined || !Number.isSafeInteger(width) || !Number.isSafeInteger(height) ||
        width < 1 || height < 1) return { kind: "unsupported" };
      const mime = png ? "image/png" : "image/jpeg";
      if (isConversationLongImage(width, height)) {
        const info = { kind: "long-image", width, height } as const;
        return !truncated && canRenderLongImage(info) && (!png || staticPng(bytes)) ? { ...info, mime } : info;
      }
      if (truncated || width > rasterEdgeLimit || height > rasterEdgeLimit || width * height > rasterPixelLimit || png && !staticPng(bytes)) {
        return { kind: "unsupported" };
      }
      return { kind: "image", mime };
    } catch { return { kind: "unsupported" }; }
  }
  const media = mediaSignature(bytes, name);
  if (media !== null) return truncated ? { kind: "unsupported" } : media;
  try {
    const text = new TextDecoder("utf-8", { fatal: true }).decode(bytes, { stream: truncated });
    return /[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]/u.test(text) ? { kind: "unsupported" } : { kind: "text", text, truncated };
  } catch { return { kind: "unsupported" }; }
}

export function useBoundedPreview(title: string, read: Read | undefined, readVisual?: Read, inlineMime?: string) {
  const [result, setResult] = useState<Readonly<{
    read: Read; readVisual: Read | undefined; title: string; inlineMime: string | undefined; preview: Preview; release: () => void;
  }> | null>(null);
  const [loadedUrl, setLoadedUrl] = useState<string | null>(null);
  useEffect(() => {
    if (read === undefined) return;
    const controller = new AbortController();
    let url: string | null = null;
    const release = () => { if (url !== null) { URL.revokeObjectURL(url); url = null; } };
    const publish = (preview: Preview) => setResult({ read, readVisual, title, inlineMime, preview, release });
    // A filename may narrow automatic display; it is not evidence for an ambiguous container.
    const signatureName = inlineMime === undefined ? title : "";
    void (async () => {
      let longImage: LongImage | undefined;
      try {
        let data = await read(controller.signal);
        if (controller.signal.aborted) return;
        let content = classifyConversationPreview(data, signatureName);
        if (content.kind === "long-image") longImage = content;
        if (data.truncated) {
          const image = imageSignature(data.bytes);
          const mime = image === "png" ? "image/png" : image === "jpg" ? "image/jpeg" : mediaSignature(data.bytes, signatureName)?.mime;
          const canReadVisual = inlineMime === undefined
            ? mime !== undefined && (longImage === undefined || canRenderLongImage(longImage))
            : mime === inlineMime && longImage === undefined;
          if (readVisual !== undefined && canReadVisual) {
            data = await readVisual(controller.signal);
            if (controller.signal.aborted) return;
            content = classifyConversationPreview(data, signatureName);
          }
        }
        if (inlineMime !== undefined && (content.kind === "long-image" || !("mime" in content) || content.mime !== inlineMime)) {
          publish({ kind: "unsupported" });
          return;
        }
        if (content.kind === "long-image") {
          if (content.mime !== undefined) url = URL.createObjectURL(new Blob([data.bytes], { type: content.mime }));
          publish({
            kind: "long-image", width: content.width, height: content.height, ...(url === null ? {} : { url }),
          });
        } else if ("mime" in content) {
          url = URL.createObjectURL(new Blob([data.bytes], { type: content.mime }));
          publish({ kind: content.kind, url });
        } else publish(content);
      } catch (cause) {
        if (!controller.signal.aborted) publish(longImage ?? { kind: "error", code: interactiveErrorCode(cause) });
      }
    })();
    return () => { controller.abort(); release(); };
  }, [read, readVisual, title, inlineMime]);
  const current = result && result.read === read && result.readVisual === readVisual && result.title === title && result.inlineMime === inlineMime
    ? result : null;
  const preview = current?.preview ?? null;
  const ready = preview !== null && "url" in preview && preview.url === loadedUrl;
  const loaded = () => { if (preview !== null && "url" in preview) setLoadedUrl(preview.url ?? null); };
  const failed = () => {
    if (current === null) return;
    current.release();
    setResult((latest) => latest !== current ? latest : { ...current, preview: preview?.kind === "long-image"
      ? { kind: "long-image", width: preview.width, height: preview.height } : { kind: "unsupported" } });
  };
  return { preview, ready, loaded, failed };
}

export function useConversationInlineMedia(title: string, mime: string | undefined, read: Read | undefined, readVisual?: Read) {
  const { preview, ready, loaded, failed } = useBoundedPreview(title, mime === undefined ? undefined : read, readVisual, mime);
  const media = preview?.kind === "image" || preview?.kind === "audio" || preview?.kind === "video" ? preview : null;
  return { media, ready, loaded, failed };
}

export function ConversationPreviewMedia({ media, title, onLoad, onError, requireVideoTrack = false }: Readonly<{
  media: VisualAsset<{ url: string }>; title: string; onLoad?: () => void; onError: () => void; requireVideoTrack?: boolean;
}>) {
  if (media.kind === "image") return <img src={media.url} alt={title} onLoad={onLoad} onError={onError} />;
  if (media.kind === "audio") return <audio controls preload="metadata" aria-label={title} src={media.url} onLoadedMetadata={onLoad} onError={onError} />;
  return <video controls playsInline preload="metadata" aria-label={title} src={media.url} onError={onError}
    onLoadedMetadata={({ currentTarget }) => {
      if (requireVideoTrack && (currentTarget.videoWidth === 0 || currentTarget.videoHeight === 0)) onError();
      else onLoad?.();
    }} />;
}

export function ConversationBoundedPreview({ title, read, readVisual, onDisplay, embedded = false }: Readonly<{
  title: string; read: Read; readVisual?: Read; onDisplay?: (loaded: boolean) => void; embedded?: boolean;
}>) {
  const { preview, ready, loaded, failed } = useBoundedPreview(title, read, readVisual);
  useEffect(() => {
    if (preview?.kind === "text" || ready) onDisplay?.(true);
    else if (preview?.kind === "unsupported" || preview?.kind === "error" ||
      preview?.kind === "long-image" && preview.url === undefined) onDisplay?.(false);
  }, [preview, ready, onDisplay]);
  return <section className="conversation-file-preview" aria-label={title} style={embedded ? { marginTop: 0, borderBlockStart: 0 } : undefined}>
    {embedded ? null : <h3>{title}</h3>}
    {preview === null ? <p role="status">正在读取预览</p>
      : preview.kind === "error" ? <p role="alert">无法读取预览（{preview.code}）。</p>
      : preview.kind === "unsupported" ? <p role="status">此格式或大小不支持内嵌预览。</p>
      : preview.kind === "long-image" ? <>
        <small>长图 · {preview.width} × {preview.height}</small>
        {preview.url === undefined ? <p role="status">无法内嵌预览这张长图，可打开原图查看完整内容。</p>
          : <div role="region" aria-label="长图预览" tabIndex={0} style={{ maxHeight: "60dvh", overflowY: "auto" }}>
            <img src={preview.url} alt={title} onLoad={loaded} onError={failed} style={{ width: "100%", maxHeight: "none" }} />
          </div>}
      </>
      : "url" in preview ? <ConversationPreviewMedia key={preview.url} media={preview} title={title} onLoad={loaded} onError={failed} />
      : <><pre><ConversationText text={preview.text || "空文件"} /></pre>{preview.truncated ? <small>仅显示文件开头的 64 KiB</small> : null}</>}
  </section>;
}
