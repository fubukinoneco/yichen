import { X } from "lucide-react";
import {
  createContext, type ReactNode, type RefObject, type SyntheticEvent, useContext, useEffect, useLayoutEffect,
  useMemo, useRef, useState,
} from "react";
import { createPortal } from "react-dom";
import {
  type ComputerUsePreviewReceipt, type ComputerUsePreviewScope,
  listComputerUsePreviews, readComputerUsePreview, subscribeComputerUsePreviews, subscribeReadOnlyFailure,
} from "../platform/computer-use-preview-runtime.js";
import "./computer-use-previews.css";

export type { ComputerUsePreviewScope } from "../platform/computer-use-preview-runtime.js";

type Selection = Readonly<{ requestId: string }> |
  Readonly<{ turnId: string; turnEpoch: string; attemptId: string }>;
type PreviewSnapshot = Readonly<{
  binding: Readonly<{ scope: ComputerUsePreviewScope }>;
  receipts: readonly ComputerUsePreviewReceipt[];
}>;

const PreviewContext = createContext<PreviewSnapshot | null>(null);

export function ReadOnlyAccessNotice({ scope, ownsRequest }: Readonly<{
  scope: Extract<ComputerUsePreviewScope, { host: "beichen" }>;
  ownsRequest: (id: string) => boolean;
}>) {
  const [notice, setNotice] = useState<{ requestId: string; expired: boolean } | null>(null);
  useEffect(() => {
    let timer: number | undefined;
    const stop = subscribeReadOnlyFailure(scope, (requestId, expired) => {
      window.clearTimeout(timer);
      setNotice({ requestId, expired });
      timer = window.setTimeout(() => setNotice(null), 10_000);
    });
    return () => { stop(); window.clearTimeout(timer); };
  }, [scope]);
  if (notice === null || !ownsRequest(notice.requestId)) return null;
  return <p className="ai-conversation-error" role="status">
    {notice.expired ? "只读截图确认已超时，本次允许未生效。" : "只读截图申请已失效，本次允许未生效。"}
    如仍需截图，请让北辰中枢（AI）重新申请。
  </p>;
}

function scopeKey(scope: ComputerUsePreviewScope | null): string | null {
  if (scope === null) return null;
  return JSON.stringify(scope.host === "beichen"
    ? [scope.host, scope.workspace_id, scope.session_id]
    : [scope.host, scope.project_id, scope.conversation_id, scope.owner_epoch, scope.design]);
}

export function ComputerUsePreviewProvider({ scope, children }: Readonly<{
  scope: ComputerUsePreviewScope | null;
  children: ReactNode;
}>) {
  const key = scopeKey(scope);
  const binding = useMemo(() => scope === null ? null : { scope }, [key]);
  const [snapshot, setSnapshot] = useState<PreviewSnapshot | null>(null);
  useEffect(() => {
    if (binding === null) {
      setSnapshot(null);
      return;
    }
    const currentBinding = binding;
    let disposed = false;
    let revision = 0;
    async function refresh() {
      if (disposed) return;
      const nextRevision = ++revision;
      // The event has no scope or authority. Retire old images until this
      // binding obtains its own fresh receipt list.
      setSnapshot(null);
      try {
        const receipts = await listComputerUsePreviews(currentBinding.scope);
        if (!disposed && nextRevision === revision) setSnapshot({ binding: currentBinding, receipts });
      } catch {
        // A failed list must not make an old receipt available again.
      }
    }
    const unsubscribe = subscribeComputerUsePreviews(() => { void refresh(); });
    void refresh();
    return () => { disposed = true; unsubscribe(); };
  }, [binding]);

  return <PreviewContext.Provider value={snapshot?.binding === binding ? snapshot : null}>
    {children}
  </PreviewContext.Provider>;
}

function matches(receipt: ComputerUsePreviewReceipt, scope: ComputerUsePreviewScope, selection: Selection) {
  if (!receipt.available || receipt.host !== scope.host || receipt.expires_at_unix_ms <= Date.now()) return false;
  if (receipt.host === "beichen") {
    return "requestId" in selection && selection.requestId.length > 0 && receipt.request_id === selection.requestId;
  }
  return "turnId" in selection && selection.turnId.length > 0 && selection.turnEpoch.length > 0 &&
    selection.attemptId.length > 0 && receipt.turn_id === selection.turnId && receipt.turn_epoch === selection.turnEpoch &&
    receipt.attempt_id === selection.attemptId;
}

export function ComputerUsePreviews(props: Selection & Readonly<{
  renderRecord?: (preview: ReactNode) => ReactNode;
  fallback?: ReactNode;
}>) {
  const snapshot = useContext(PreviewContext);
  if (snapshot === null) return props.fallback ?? null;
  const { scope } = snapshot.binding;
  const receipts = snapshot.receipts.filter((receipt) => matches(receipt, scope, props));
  if (receipts.length === 0) return props.fallback ?? null;
  const preview = <span className="computer-use-previews">
    {receipts.map((receipt) => <PreviewSlot key={`${receipt.preview_ref}:${receipt.expires_at_unix_ms}`} scope={scope} receipt={receipt} />)}
  </span>;
  return props.renderRecord === undefined ? preview : props.renderRecord(preview);
}

function blockImageTransfer(event: SyntheticEvent) {
  event.preventDefault();
  event.stopPropagation();
}

function canShow(anchor: HTMLSpanElement | null, deadline: number) {
  return anchor !== null && anchor.isConnected && Date.now() < deadline && document.visibilityState !== "hidden" &&
    anchor.getClientRects().length > 0 &&
    (anchor.checkVisibility?.({ checkOpacity: true, checkVisibilityCSS: true }) ?? true);
}

function PreviewSlot({ scope, receipt }: Readonly<{
  scope: ComputerUsePreviewScope;
  receipt: ComputerUsePreviewReceipt;
}>) {
  const anchor = useRef<HTMLSpanElement>(null);
  const inViewport = useRef(false);
  const [visible, setVisible] = useState(false);
  const [invalid, setInvalid] = useState(false);
  const deadline = receipt.expires_at_unix_ms;
  useLayoutEffect(() => {
    const node = anchor.current;
    if (invalid || node === null || typeof IntersectionObserver !== "function") return;
    let timer: number | undefined;
    function syncVisibility() { setVisible(inViewport.current && canShow(node, deadline)); }
    function watchExpiry() {
      const delay = deadline - Date.now();
      if (delay <= 0) setInvalid(true);
      else timer = window.setTimeout(watchExpiry, Math.min(delay, 2_147_483_647));
    }
    const observer = new IntersectionObserver(([entry]) => {
      inViewport.current = entry?.isIntersecting === true && entry.intersectionRatio > 0;
      syncVisibility();
    }, { threshold: [0, 0.01] });
    observer.observe(node);
    document.addEventListener("visibilitychange", syncVisibility);
    watchExpiry();
    return () => {
      inViewport.current = false;
      observer.disconnect();
      window.clearTimeout(timer);
      document.removeEventListener("visibilitychange", syncVisibility);
    };
  }, [deadline, invalid]);

  if (invalid || Date.now() >= deadline || typeof IntersectionObserver !== "function") return null;
  return <span ref={anchor} className="computer-use-preview-slot" onContextMenu={blockImageTransfer} onDragStart={blockImageTransfer}>
    {visible ? <VisiblePreview scope={scope} receipt={receipt} anchor={anchor} inViewport={inViewport}
      onUnavailable={() => setInvalid(true)} /> : null}
  </span>;
}

type Frame = Readonly<{ blob: Blob; thumbnail: string; receipt: ComputerUsePreviewReceipt }>;

function VisiblePreview({ scope, receipt, anchor, inViewport, onUnavailable }: Readonly<{
  scope: ComputerUsePreviewScope;
  receipt: ComputerUsePreviewReceipt;
  anchor: RefObject<HTMLSpanElement | null>;
  inViewport: RefObject<boolean>;
  onUnavailable: () => void;
}>) {
  const [frame, setFrame] = useState<Frame | null>(null);
  const [expanded, setExpanded] = useState<string | null>(null);
  const deadline = receipt.expires_at_unix_ms;
  useLayoutEffect(() => {
    let disposed = false;
    let thumbnail: string | null = null;
    function current() { return !disposed && inViewport.current && canShow(anchor.current, deadline); }
    if (!current()) return;
    void readComputerUsePreview(scope, receipt).then((bytes) => {
      if (!current()) return;
      const blob = new Blob([bytes], { type: "image/png" });
      thumbnail = URL.createObjectURL(blob);
      setFrame({ blob, thumbnail, receipt });
    }).catch(() => { if (current()) onUnavailable(); });
    return () => {
      disposed = true;
      if (thumbnail !== null) URL.revokeObjectURL(thumbnail);
    };
  }, [scope, receipt, anchor, inViewport, deadline]);

  if (frame === null || frame.receipt !== receipt) return null;
  const target = anchor.current?.closest(".ui-next") ?? document.body;
  return <>
    <button type="button" className="computer-use-preview-button" aria-haspopup="dialog"
      onClick={(event) => {
        event.stopPropagation();
        if (inViewport.current && canShow(anchor.current, deadline)) setExpanded(frame.thumbnail);
      }}>
      <img src={frame.thumbnail} alt="" draggable={false} onError={onUnavailable} />
      <span>查看图像</span>
    </button>
    {expanded === frame.thumbnail ? createPortal(<ExpandedPreview blob={frame.blob} deadline={deadline}
      onClose={() => setExpanded(null)} onUnavailable={onUnavailable} />, target) : null}
  </>;
}

function ExpandedPreview({ blob, deadline, onClose, onUnavailable }: Readonly<{
  blob: Blob;
  deadline: number;
  onClose: () => void;
  onUnavailable: () => void;
}>) {
  const dialog = useRef<HTMLDialogElement>(null);
  const image = useRef<HTMLImageElement>(null);
  useLayoutEffect(() => {
    const panel = dialog.current;
    const node = image.current;
    if (panel === null || node === null) return;
    if (Date.now() >= deadline) { onUnavailable(); return; }
    let url: string | null = null;
    try {
      panel.showModal();
      // The modal owns its URL. Dismissing it releases the full-size view
      // without a second IPC read or affecting a still-visible thumbnail.
      url = URL.createObjectURL(blob);
      node.src = url;
    } catch {
      onClose();
    }
    return () => {
      if (panel.open) panel.close();
      node.removeAttribute("src");
      if (url !== null) URL.revokeObjectURL(url);
    };
  }, [blob, deadline]);

  return <dialog ref={dialog} className="computer-use-preview-dialog" aria-label="截图预览"
    onContextMenu={blockImageTransfer} onDragStart={blockImageTransfer}
    onCancel={(event) => { event.preventDefault(); onClose(); }}
    onClick={(event) => { if (event.target === event.currentTarget) onClose(); }}>
    <div className="computer-use-preview-dialog-content">
      <button type="button" className="computer-use-preview-close" aria-label="关闭预览" title="关闭预览" onClick={onClose}>
        <X size={17} aria-hidden="true" />
      </button>
      <img ref={image} alt="工具截图" draggable={false} onError={onUnavailable} />
    </div>
  </dialog>;
}
