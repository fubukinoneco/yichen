import { useLayoutEffect, useRef, useState } from "react";

import type {
  DocumentReaderAnchor,
  DocumentReaderPage,
  DocumentReaderSession,
} from "./document-reader.js";

export type DocumentReaderPageRendererProps = Readonly<{
  session: DocumentReaderSession;
  anchor: DocumentReaderAnchor;
  zoom: number;
  renderRevision: number;
  label: string;
  onPageReady?: (page: DocumentReaderPage) => void;
  onError?: (error: unknown) => void;
}>;

type RenderedPage = Readonly<{
  session: DocumentReaderSession;
  anchor: DocumentReaderAnchor;
  zoom: number;
  renderRevision: number;
  page: DocumentReaderPage;
}>;

const sessionRenderIds = new WeakMap<DocumentReaderSession, number>();
let nextSessionRenderId = 1;

export function DocumentReaderPageRenderer({
  session,
  anchor,
  zoom,
  renderRevision,
  label,
  onPageReady,
  onError,
}: DocumentReaderPageRendererProps) {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const officeHostRef = useRef<HTMLDivElement>(null);
  const callbacksRef = useRef({ onError, onPageReady });
  const [rendered, setRendered] = useState<RenderedPage | null>(null);
  const [busy, setBusy] = useState(true);
  const anchorVersion = anchor.version;
  const anchorKind = anchor.kind;
  const anchorIndex = anchor.index;
  const normalizedZoom = Number.isFinite(zoom)
    ? Math.max(0.5, Math.min(3, zoom))
    : 1;
  const textStyle = { fontSize: `${Math.round(15 * normalizedZoom)}px` };
  const canvasKey = sessionRenderId(session);
  const officePreview =
    anchorKind === "section" && session.renderOfficeDocument !== undefined;
  const page =
    rendered !== null &&
    rendered.session === session &&
    rendered.anchor.version === anchor.version &&
    rendered.anchor.kind === anchor.kind &&
    rendered.anchor.index === anchor.index &&
    rendered.zoom === normalizedZoom &&
    rendered.renderRevision === renderRevision
      ? rendered.page
      : null;

  useLayoutEffect(() => {
    callbacksRef.current = { onError, onPageReady };
  }, [onError, onPageReady]);

  useLayoutEffect(() => {
    let active = true;
    const abortController = new AbortController();
    const canvas = canvasRef.current;
    const officeHost = officeHostRef.current;
    const renderAnchor: DocumentReaderAnchor = {
      version: anchorVersion,
      kind: anchorKind,
      index: anchorIndex,
    };
    setBusy(true);
    setRendered(null);
    if (anchorKind === "page" && canvas !== null) {
      clearPdfCanvas(canvas);
    }
    if (officePreview && officeHost !== null) {
      clearOfficePreview(officeHost);
    }
    const load =
      anchorKind === "page"
        ? canvas === null
          ? Promise.reject(new Error("reader.canvas_unavailable"))
          : session.renderPdfPage(
              canvas,
              renderAnchor,
              Math.round(normalizedZoom * 100),
              abortController.signal,
            )
        : officePreview
          ? officeHost === null
            ? Promise.reject(new Error("reader.office_host_unavailable"))
            : (session.renderOfficeDocument?.(
                officeHost,
                renderAnchor,
                Math.round(normalizedZoom * 100),
                abortController.signal,
              ) ??
              Promise.reject(new Error("reader.office_renderer_unavailable")))
          : session.read(renderAnchor, abortController.signal);
    void load.then(
      (nextPage) => {
        if (!active) return;
        setRendered({
          session,
          anchor: renderAnchor,
          zoom: normalizedZoom,
          renderRevision,
          page: nextPage,
        });
        setBusy(false);
        callbacksRef.current.onPageReady?.(nextPage);
      },
      (error: unknown) => {
        if (!active) return;
        if (anchorKind === "page" && canvasRef.current !== null) {
          clearPdfCanvas(canvasRef.current);
        }
        setBusy(false);
        callbacksRef.current.onError?.(error);
      },
    );
    return () => {
      active = false;
      abortController.abort();
      if (officeHost !== null) clearOfficePreview(officeHost);
    };
  }, [
    anchorIndex,
    anchorKind,
    anchorVersion,
    normalizedZoom,
    officePreview,
    renderRevision,
    session,
  ]);

  return (
    <section
      className="reader-document-tool"
      aria-busy={busy}
      aria-label={label}
    >
      <canvas
        key={canvasKey}
        ref={canvasRef}
        className="reader-document-tool__canvas"
        hidden={anchor.kind !== "page" || page === null}
        aria-hidden={anchor.kind === "page"}
      />
      <div
        ref={officeHostRef}
        className="reader-document-tool__office"
        hidden={!officePreview}
        role="document"
        aria-label={officePreview ? `${label} 原始页面预览` : undefined}
      />
      {anchor.kind === "page" && page !== null ? (
        <article
          className="reader-document-tool__pdf-text"
          style={PDF_ACCESSIBLE_TEXT_STYLE}
          aria-label={`${label}，${page.title ?? "当前页"}文本`}
        >
          {page.text.length > 0 ? page.text : "这一页没有可提取的文本。"}
        </article>
      ) : null}
      {anchor.kind !== "page" && page !== null && !officePreview ? (
        page.imageUrl != null ? (
          <img
            className="reader-document-tool__image"
            src={page.imageUrl}
            alt={page.title ?? label}
            draggable={false}
            style={{
              maxWidth: "none",
              width: `${Math.round(normalizedZoom * 100)}%`,
            }}
          />
        ) : page.sanitizedHtml === null ? (
          <pre className="reader-document-tool__plain" style={textStyle}>
            {page.text}
          </pre>
        ) : (
          <article
            className="reader-document-tool__markup"
            style={textStyle}
            // biome-ignore lint/security/noDangerouslySetInnerHtml: The reader tool renders only its own DOMPurify allowlist output.
            dangerouslySetInnerHTML={{ __html: page.sanitizedHtml }}
          />
        )
      ) : null}
      {busy ? (
        <span className="reader-document-tool__loading" role="status">
          正在载入页面
        </span>
      ) : null}
    </section>
  );
}

function sessionRenderId(session: DocumentReaderSession): number {
  const existing = sessionRenderIds.get(session);
  if (existing !== undefined) return existing;
  const created = nextSessionRenderId;
  nextSessionRenderId += 1;
  sessionRenderIds.set(session, created);
  return created;
}

function clearPdfCanvas(canvas: HTMLCanvasElement): void {
  canvas.width = 1;
  canvas.height = 1;
}

function clearOfficePreview(host: HTMLElement): void {
  host.replaceChildren();
  host.shadowRoot?.replaceChildren();
}

const PDF_ACCESSIBLE_TEXT_STYLE = Object.freeze({
  border: 0,
  clip: "rect(0 0 0 0)",
  height: "1px",
  inset: "0 auto auto 0",
  margin: 0,
  overflow: "hidden",
  padding: 0,
  position: "absolute",
  whiteSpace: "nowrap",
  width: "1px",
} as const);
