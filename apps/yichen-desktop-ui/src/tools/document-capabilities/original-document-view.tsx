import { useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore } from "react";
import { ChevronLeft, ChevronRight } from "lucide-react";

import { DocumentReaderPageRenderer } from "../document-reader/document-reader-view.js";
import type { DocumentReaderAnchor, DocumentReaderSession } from "../document-reader/document-reader.js";
import { requireStandardTextEditorTool } from "../standard-tools/text-editor.js";
import type { DocumentCapabilityReason } from "./document-capabilities.js";
import type { OriginalDocumentSession } from "./original-document-session.js";
import "./original-document-view.css";

export type OriginalDocumentViewProps = Readonly<{
  session: OriginalDocumentSession;
  presentation: "read" | "quick" | "full";
  label?: string;
  onError?: (error: unknown) => void;
}>;

const reasons: Record<DocumentCapabilityReason, string> = {
  format_unsupported: "此文件格式尚不支持。",
  feature_not_roundtrippable: "此文件的部分结构尚不能安全保存。",
  engine_unavailable: "专业文档引擎未连接。",
  permission_denied: "当前来源没有写入授权。",
  source_readonly: "源文件为只读。",
  protected_document: "文件保护状态不允许编辑。",
  source_changed: "源文件已变化，请重新打开后比较草稿。",
  source_unavailable: "源文件暂不可用。",
  reference_expired: "文件授权已过期。",
  readonly_projection: "当前为阅读视图。",
  read_only_artifact: "来源工件为只读。",
  product_readonly: "此格式仅支持阅读。",
};

export { reasons as documentCapabilityReasonLabels };

export function OriginalDocumentView({ session, presentation, label, onError }: OriginalDocumentViewProps) {
  const snapshot = useSyncExternalStore(session.subscribe, session.getSnapshot, session.getSnapshot);
  const [load, setLoad] = useState<{ owner: OriginalDocumentSession; revision: number; retry: number; reader: DocumentReaderSession | null } | null>(null);
  const [retry, setRetry] = useState(0);
  const frame = useRef<HTMLIFrameElement>(null);
  const viewport = useRef<HTMLDivElement>(null);
  const [position, setPosition] = useState<DocumentReaderAnchor | null>(() => session.getViewState().anchor);
  const errorCallback = useRef(onError);
  errorCallback.current = onError;
  const editable = presentation !== "read" && snapshot.capabilities.actions.edit.enabled && (presentation !== "quick" || snapshot.capabilities.actions.quick.enabled);
  const sourceEditing = snapshot.sourceText !== null && (presentation !== "read" || snapshot.format === "plain_text");
  const office = snapshot.officeSession;
  const needsReader = !sourceEditing && office === null && snapshot.capabilities.actions.read.enabled;
  const currentLoad = load?.owner === session && load.revision === snapshot.revision && load.retry === retry ? load : null;
  const reader = currentLoad?.reader ?? null;

  useLayoutEffect(() => {
    const state = session.getViewState();
    setPosition(state.anchor);
    const scroller = viewport.current;
    if (scroller !== null) { scroller.scrollTop = state.scrollTop; scroller.scrollLeft = state.scrollLeft; }
    return () => {
      if (scroller !== null) session.updateViewState({ scrollTop: scroller.scrollTop, scrollLeft: scroller.scrollLeft });
    };
  }, [session, presentation]);

  useEffect(() => {
    let active = true;
    if (needsReader) void session.getReader().then((nextReader) => {
      if (active) setLoad({ owner: session, revision: snapshot.revision, retry, reader: nextReader });
    }, () => {
      if (active) setLoad({ owner: session, revision: snapshot.revision, retry, reader: null });
    });
    return () => { active = false; };
  }, [session, snapshot.revision, needsReader, retry]);

  useLayoutEffect(() => {
    if (reader !== null && viewport.current !== null) {
      const state = session.getViewState();
      viewport.current.scrollTop = state.scrollTop;
      viewport.current.scrollLeft = state.scrollLeft;
    }
  }, [session, reader]);

  useEffect(() => {
    if (office === null) return;
    const receive = (event: MessageEvent) => {
      if (event.source !== frame.current?.contentWindow) return;
      if (!editable) return;
      void session.handleOfficeEvent(event).catch((cause: unknown) => errorCallback.current?.(cause));
    };
    window.addEventListener("message", receive);
    return () => window.removeEventListener("message", receive);
  }, [session, office, editable]);

  const title = label ?? snapshot.displayName;
  const readReason = snapshot.capabilities.actions.read.reason;
  if (!snapshot.capabilities.actions.read.enabled) return <div className="original-document-view original-document-view--unavailable" role="status">{reasons[readReason ?? "engine_unavailable"]}</div>;
  if (office !== null) {
    if (snapshot.officeTransitioning) return <div className="original-document-view" role="status" aria-busy="true">正在切换文档视图…</div>;
    if (!editable && office.mode === "edit") return <div className="original-document-view original-document-view--unavailable" role="status">{reasons[snapshot.capabilities.actions.edit.reason ?? "readonly_projection"]}</div>;
    return <div className="original-document-view original-document-view--office" aria-label={title}>
      <iframe ref={frame} src={office.frameUrl} title={title} sandbox="allow-scripts allow-same-origin" referrerPolicy="no-referrer" allow="" />
    </div>;
  }
  if (sourceEditing && session.buffer !== null) {
    const Renderer = requireStandardTextEditorTool().renderer;
    return <div className="original-document-view original-document-view--source">
      <Renderer buffer={session.buffer} presentation={presentation} label={title}
        configuration={{ contract_version: 2, editor_id: `original:${snapshot.sourceId}`, format: "plain_text", read_only: !editable, enabled_features: [], max_content_bytes: 33_554_432 }}
        initialContent={session.buffer.getSnapshot().content}
        onContentChange={(_content, valid) => { if (!valid) errorCallback.current?.(new Error("document.source_capacity_reached")); }}
        onValidationError={() => errorCallback.current?.(new Error("document.source_validation_failed"))} />
    </div>;
  }
  if (currentLoad && reader === null) return <div className="original-document-view original-document-view--unavailable" role="alert">
    <p>文件读取失败；原文件未更改。</p>
    <button type="button" className="command-button" onClick={() => setRetry(value => value + 1)}>重新读取文件</button>
  </div>;
  if (reader === null) return <div className="original-document-view" role="status" aria-busy="true">正在读取文件…</div>;
  const info = reader.snapshot();
  const initialAnchor: DocumentReaderAnchor = info.outline[0]?.anchor ?? { version: 1, kind: info.format === "pdf" ? "page" : "section", index: 0 };
  const anchor = position !== null && position.kind === initialAnchor.kind ? { ...position, index: Math.max(0, Math.min(info.pageCount - 1, position.index)) } : initialAnchor;
  const navigate = (index: number) => {
    const next = { ...anchor, index: Math.max(0, Math.min(info.pageCount - 1, index)) };
    setPosition(next); session.updateViewState({ anchor: next, scrollTop: 0, scrollLeft: 0 });
    if (viewport.current !== null) viewport.current.scrollTop = 0;
  };
  return <div className="original-document-view original-document-view--reader">
    <div ref={viewport} className="original-document-view__reader-scroll" onScroll={(event) => session.updateViewState({ scrollTop: event.currentTarget.scrollTop, scrollLeft: event.currentTarget.scrollLeft })}>
      <OriginalReaderPage key={`${anchor.version}:${anchor.kind}:${anchor.index}:${snapshot.revision}`} reader={reader} anchor={anchor}
        revision={snapshot.revision} label={title} />
    </div>
    {info.pageCount > 1 && <nav className="original-document-view__navigation" aria-label="文档位置">
      <button type="button" title="上一页或章节" aria-label="上一页或章节" disabled={anchor.index === 0} onClick={() => navigate(anchor.index - 1)}><ChevronLeft size={16} /></button>
      <input type="number" aria-label="当前页或章节" min={1} max={info.pageCount} value={anchor.index + 1} onChange={(event) => { const index = event.currentTarget.valueAsNumber; if (Number.isSafeInteger(index)) navigate(index - 1); }} />
      <span>/ {info.pageCount}</span>
      <button type="button" title="下一页或章节" aria-label="下一页或章节" disabled={anchor.index >= info.pageCount - 1} onClick={() => navigate(anchor.index + 1)}><ChevronRight size={16} /></button>
      {info.outline.length > 1 && <select aria-label="文档目录" value={String(anchor.index)} onChange={(event) => navigate(Number(event.currentTarget.value))}>
        {!info.outline.some((entry) => entry.anchor.index === anchor.index) && <option value={anchor.index}>{anchor.index + 1}</option>}
        {info.outline.map((entry, index) => <option key={`${entry.anchor.index}:${index}`} value={entry.anchor.index}>{entry.label}</option>)}
      </select>}
    </nav>}
  </div>;
}

function OriginalReaderPage({reader, anchor, revision, label}: {
  reader: DocumentReaderSession; anchor: DocumentReaderAnchor; revision: number; label: string;
}) {
  const [failed, setFailed] = useState(false);
  if (failed) return <div role="alert">
    <p>第 {anchor.index + 1} 页或章节无法显示。</p>
    <button type="button" className="command-button" onClick={() => setFailed(false)}>重试当前页</button>
  </div>;
  return <DocumentReaderPageRenderer session={reader} anchor={anchor} zoom={1} renderRevision={revision} label={label}
    onError={() => setFailed(true)} />;
}
