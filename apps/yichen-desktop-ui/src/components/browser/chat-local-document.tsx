import { ExternalLink, FileCode2, Globe, ScanLine, X } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { ConversationDeliveryCard } from "../../ai/conversation-delivery-card.js";
import type { ChatDocumentOffer, ChatDocumentTarget, ChatPublicPageOffer } from "../../platform/chat-browser-runtime.js";
import "./chat-local-document.css";

export type ChatDocumentBinding = Readonly<{
  key: string;
  target: ChatDocumentTarget;
  active: boolean;
  canReveal: () => boolean;
  reveal: () => void;
}>;

export type ChatDocumentController = Readonly<{
  read: (target: ChatDocumentTarget) => Promise<readonly ChatDocumentOffer[]>;
  open: (key: string, target: ChatDocumentTarget, intentId: string) => Promise<void>;
  subscribe: (invalidate: () => void) => Promise<() => void>;
  publicPages?: Readonly<{
    read: (target: ChatDocumentTarget) => Promise<readonly ChatPublicPageOffer[]>;
    open: (key: string, target: ChatDocumentTarget, id: string) => Promise<void>;
    subscribe: (invalidate: () => void) => Promise<() => void>;
  }>;
}>;

type Display = Readonly<{ key: string; offers: readonly ChatDocumentOffer[]; problem: string | null }>;

export function canAutoRevealChatDocument(compact: boolean, suppressed: boolean, occupiedByOtherView = false): boolean {
  return !compact && !suppressed && !occupiedByOtherView;
}

export function ChatLocalDocument({
  binding, controller,
}: Readonly<{ binding: ChatDocumentBinding; controller: ChatDocumentController | null }>): ReactNode {
  return <>
    {controller?.publicPages === undefined ? null : <ChatPublicPages key={binding.key}
      binding={binding} port={controller.publicPages} />}
    <LocalHtmlDelivery binding={binding} controller={controller} />
  </>;
}

function ChatPublicPages({ binding, port }: Readonly<{
  binding: ChatDocumentBinding;
  port: NonNullable<ChatDocumentController["publicPages"]>;
}>) {
  const latest = useRef(binding);
  latest.current = binding;
  const [offers, setOffers] = useState<readonly ChatPublicPageOffer[]>([]);
  const [panel, setPanel] = useState(false);
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState(false);
  const clicked = useRef(new Set<string>());
  const opening = useRef(false);
  const dialog = useRef<HTMLDialogElement>(null);
  const refresh = useRef<(() => void) | null>(null);

  useEffect(() => {
    if (!binding.active) { setPanel(false); setOffers([]); return; }
    let live = true, reading = false, dirty = false;
    let stop: (() => void) | undefined;
    const read = () => {
      if (!live || document.visibilityState === "hidden") return;
      dirty = true;
      if (reading) return;
      reading = true;
      void (async () => {
        try {
          while (dirty && live) {
            dirty = false;
            const next = await port.read(binding.target);
            if (live) {
              const ids = new Set(next.map(({ id }) => id));
              for (const id of clicked.current) if (!ids.has(id)) clicked.current.delete(id);
              setOffers(next);
            }
          }
        } catch { if (live) setOffers([]); }
        finally { reading = false; }
      })();
    };
    refresh.current = read;
    void port.subscribe(read).then((unsubscribe) => { if (live) stop = unsubscribe; else unsubscribe(); }, read);
    document.addEventListener("visibilitychange", read);
    return () => { live = false; refresh.current = null; stop?.(); document.removeEventListener("visibilitychange", read); };
  }, [binding.active, binding.target, port]);

  useEffect(() => {
    if (!panel || !binding.active) return;
    const node = dialog.current;
    node?.showModal();
    return () => node?.close();
  }, [panel, binding.active]);

  async function open(id: string) {
    if (!binding.active || opening.current || clicked.current.has(id)) return;
    clicked.current.add(id);
    opening.current = true;
    setBusy(true);
    setProblem(false);
    try {
      await port.open(binding.key, binding.target, id);
      if (latest.current.key === binding.key && latest.current.active && refresh.current !== null) {
        setPanel(false);
        latest.current.reveal();
      }
    } catch { if (refresh.current !== null) setProblem(true); }
    finally {
      opening.current = false;
      setBusy(false);
      refresh.current?.();
    }
  }

  if (!binding.active || (!panel && offers.length === 0)) return null;
  const label = `网页交付（${offers.length}）`;
  return <>
    <button type="button" className="interactive-session__control chat-local-document__trigger"
      title={label} aria-label={label} aria-haspopup="dialog" onClick={() => setPanel(true)}>
      <Globe size={16} aria-hidden="true" /><span aria-hidden="true">{offers.length}</span>
    </button>
    {panel ? <dialog ref={dialog} className="chat-local-document__offers" aria-label="网页交付"
      onClose={(event) => { if (!event.currentTarget.open) setPanel(false); }}>
      <header><h3>网页交付</h3><button type="button" className="chat-local-document__close" title="关闭" aria-label="关闭网页交付"
        onClick={() => dialog.current?.close()}><X size={17} aria-hidden="true" /></button></header>
      {problem ? <p role="status" className="chat-local-document__problem">未能确认网页打开，请查看侧栏。</p> : null}
      <ul className="chat-local-document__list">{offers.map(({ id, origin }) => <li key={id}>
        <ConversationDeliveryCard displayName={origin} detail="网页" actionIcon={ExternalLink}
          actionLabel={`打开网页：${origin}`} disabled={busy || clicked.current.has(id)} onOpen={() => void open(id)} />
      </li>)}</ul>
    </dialog> : null}
  </>;
}

function LocalHtmlDelivery({ binding, controller }: Readonly<{
  binding: ChatDocumentBinding; controller: ChatDocumentController | null;
}>): ReactNode {
  const latest = useRef(binding);
  latest.current = binding;
  const attempted = useRef(new Set<string>());
  const automatic = useRef(new Set<string>());
  const writing = useRef(false);
  const [result, setResult] = useState<Display | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [panelKey, setPanelKey] = useState<string | null>(null);
  const panelVisible = useRef(false);
  panelVisible.current = panelKey === binding.key && binding.active;
  const shown = result?.key === binding.key ? result : null;
  const request = useRef<{ refresh: () => void } | null>(null);

  async function open(offer: ChatDocumentOffer) {
    if (controller === null || !binding.active || writing.current || offer.status === "unavailable") return;
    const key = binding.key;
    if (offer.status === "pending" && attempted.current.has(offer.intent_id)) return;
    attempted.current.add(offer.intent_id);
    writing.current = true;
    setBusy(offer.intent_id);
    try {
      await controller.open(key, binding.target, offer.intent_id);
      if (latest.current.key === key && latest.current.active) {
        setPanelKey(null);
        latest.current.reveal();
      }
    } catch {
      // A lost acknowledgement is not evidence that the intent was unused.
      // The only follow-up is the scoped, read-only offers/receipt request.
      if (latest.current.key === key && latest.current.active) {
        setResult(current => current?.key !== key ? current
          : { ...current, problem: "本地预览未确认，请查看回执或关闭不用的标签。" });
      }
    } finally {
      writing.current = false;
      setBusy(value => value === offer.intent_id ? null : value);
      request.current?.refresh();
    }
  }

  useEffect(() => setPanelKey(null), [binding.key, binding.active, controller]);

  useEffect(() => {
    if (controller === null || !binding.active) return;
    let cancelled = false;
    let dirty = false;
    let busy = false;
    let unsubscribe: (() => void) | undefined;
    const key = binding.key;
    const current = () => !cancelled && latest.current.key === key && latest.current.active
      && document.visibilityState !== "hidden";
    const refresh = () => {
      if (!current()) return;
      dirty = true;
      if (busy) return;
      busy = true;
      void (async () => {
        try {
          while (dirty && current()) {
            dirty = false;
            const offers = await controller.read(binding.target);
            if (!current()) return;
            // The owner orders receipts oldest to newest. A pending older receipt
            // must not seize the sidebar when a newer offer was already handled.
            const newest = offers.at(-1);
            const candidate = newest?.status === "pending" && !automatic.current.has(newest.intent_id) ? newest : undefined;
            for (const offer of offers) automatic.current.add(offer.intent_id);
            const alive = new Set(offers.map(offer => offer.intent_id));
            for (const id of attempted.current) if (!alive.has(id)) attempted.current.delete(id);
            if (automatic.current.size > 320) {
              automatic.current = new Set([...automatic.current].slice(-240));
            }
            setResult(previous => ({ key, offers, problem: previous?.key === key
              && offers.some(offer => offer.status === "pending" && attempted.current.has(offer.intent_id))
              ? previous.problem : null }));
            if (candidate === undefined || writing.current || panelVisible.current || !latest.current.canReveal()
              || attempted.current.has(candidate.intent_id)) continue;
            attempted.current.add(candidate.intent_id);
            writing.current = true;
            setBusy(candidate.intent_id);
            try {
              await controller.open(key, binding.target, candidate.intent_id);
              if (current() && !panelVisible.current && latest.current.canReveal()) latest.current.reveal();
            } catch {
              if (current()) setResult(previous => previous?.key !== key ? previous
                : { ...previous, problem: "本地预览未确认，请查看回执或关闭不用的标签。" });
            } finally {
              writing.current = false;
              setBusy(value => value === candidate.intent_id ? null : value);
            }
            dirty = true;
          }
        } catch {
          if (current()) setResult(null);
        } finally { busy = false; }
      })();
    };
    request.current = { refresh };
    void controller.subscribe(refresh).then(stop => {
      if (cancelled) stop();
      else unsubscribe = stop;
    }, refresh);
    document.addEventListener("visibilitychange", refresh);
    return () => {
      cancelled = true;
      unsubscribe?.();
      request.current = null;
      document.removeEventListener("visibilitychange", refresh);
    };
  }, [controller, binding.key, binding.target, binding.active]);

  if (!binding.active || shown === null || shown.offers.length === 0) return null;
  const label = `HTML 交付物（${shown.offers.length}）`;
  return <>
    <button type="button" className="interactive-session__control chat-local-document__trigger"
      aria-label={label} aria-haspopup="dialog" title={shown.problem === null ? label : `${shown.problem} ${label}`}
      onClick={() => setPanelKey(binding.key)}>
      {shown.problem === null ? <FileCode2 size={16} aria-hidden="true" /> : <ScanLine size={16} aria-hidden="true" />}
      <span aria-hidden="true">{shown.offers.length}</span>
    </button>
    {panelKey !== binding.key ? null : <ChatLocalDocumentOffers shown={shown} busy={busy !== null} attempted={attempted.current}
      onClose={() => setPanelKey(null)} open={open} refresh={() => request.current?.refresh()} />}
  </>;
}

function ChatLocalDocumentOffers({ shown, busy, attempted, onClose, open, refresh }: Readonly<{
  shown: Display;
  busy: boolean;
  attempted: ReadonlySet<string>;
  onClose: () => void;
  open: (offer: ChatDocumentOffer) => Promise<void>;
  refresh: () => void;
}>) {
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const node = dialog.current;
    if (node === null) return;
    node.showModal();
    return () => node.close();
  }, []);
  return <dialog ref={dialog} className="chat-local-document__offers" aria-label="HTML 交付物"
    onClose={(event) => { if (!event.currentTarget.open) onClose(); }}>
    <header>
      <h3>HTML 交付物</h3>
      <button type="button" className="chat-local-document__close" aria-label="关闭 HTML 交付物" title="关闭"
        onClick={() => dialog.current?.close()}><X size={17} aria-hidden="true" /></button>
    </header>
    {shown.problem === null ? null : <p className="chat-local-document__problem" role="status">{shown.problem}</p>}
    <ul className="chat-local-document__list">
      {[...shown.offers].reverse().map((offer) => {
        const unresolved = offer.status === "pending" && attempted.has(offer.intent_id);
        const detail = offer.status === "unavailable" ? "预览不可用" : offer.status === "opened" ? "已打开"
          : unresolved ? "打开结果未确认" : "待打开";
        return <li key={offer.intent_id}>
          <ConversationDeliveryCard displayName={offer.display_name} mimeType="text/html" detail={detail}
            {...(offer.status === "unavailable" ? {} : unresolved ? {
              onOpen: refresh, actionIcon: ScanLine, actionLabel: `读取${offer.display_name}预览回执`, disabled: busy,
            } : { onOpen: () => void open(offer), actionLabel: `预览${offer.display_name}`, disabled: busy })} />
        </li>;
      })}
    </ul>
  </dialog>;
}
