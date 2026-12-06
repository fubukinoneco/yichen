import { Globe, Pin, Plus, RefreshCw, X } from "lucide-react";
import { type ReactNode, useEffect, useRef, useState } from "react";

import { DesktopRuntimeError } from "../../core/desktop-runtime-error.js";
import { hasNativeBrowserRuntime } from "../../platform/browser-runtime.js";
import { createChatBrowserPageRuntime, type ChatBrowserProjection, type NativeChatBrowserSession } from "../../platform/chat-browser-runtime.js";
import { conversationSessionKey, type ConversationSessionRef } from "../../platform/conversation-session-runtime.js";
import { FullPageLayer } from "../../ui/full-page-layer.js";
import { BrowserWindowView } from "./browser-window-view.js";
import type { ChatDocumentController } from "./chat-local-document.js";

export type ConversationBrowserRender = (session: ConversationSessionRef, active: boolean) => ReactNode;
export type ConversationLinkOpen = (session: ConversationSessionRef, url: string) => Promise<void>;
type WorkspaceController = Readonly<{
  renderBrowser: ConversationBrowserRender;
  openLink: ConversationLinkOpen | null;
  documents: ChatDocumentController | null;
  closeError: string | null;
  requestClose: (onClose: () => void) => Promise<void>;
}>;

function operationError(error: unknown, fallback: string) {
  return error instanceof DesktopRuntimeError && error.code === "browser.chat_limit_reached"
    ? "会话浏览器标签已满"
    : fallback;
}

export function ChatBrowserFullPage({
  enabled,
  onClose,
  children,
}: Readonly<{
  enabled: boolean;
  onClose: () => void;
  children: (renderBrowser: ConversationBrowserRender) => ReactNode;
}>) {
  return <ChatBrowserWorkspace enabled={enabled}>{({ renderBrowser, closeError, requestClose }) =>
    <FullPageLayer title="AI 对话" showTerminal={false} onClose={() => void requestClose(onClose)}>
      {closeError && <p className="chat-browser-workspace__page-error" role="alert">{closeError}</p>}
      {children(renderBrowser)}
    </FullPageLayer>
  }</ChatBrowserWorkspace>;
}

export function ChatBrowserWorkspace({ enabled, nativeSession, children }: Readonly<{
  enabled: boolean;
  nativeSession?: NativeChatBrowserSession;
  children: (controller: WorkspaceController) => ReactNode;
}>) {
  const [runtime] = useState(() => createChatBrowserPageRuntime(nativeSession));
  const [projection, setProjection] = useState<ChatBrowserProjection | null>(null);
  const [selection, setSelection] = useState<ReadonlyMap<string, string>>(() => new Map());
  const [browserVisible, setBrowserVisible] = useState(false);
  const [busy, setBusy] = useState(false);
  const [scopeReady, setScopeReady] = useState(false);
  const [refresh, setRefresh] = useState(0);
  const [closing, setClosing] = useState(false);
  const [closeError, setCloseError] = useState<string | null>(null);
  const [tabError, setTabError] = useState<string | null>(null);
  const closeInFlight = useRef(false);
  const lifetime = useRef(0);
  const available = enabled && hasNativeBrowserRuntime();
  const [documents] = useState<ChatDocumentController>(() => ({
    read: runtime.documentOffers,
    subscribe: runtime.subscribeDocumentChanges,
    publicPages: {
      read: runtime.publicPageOffers,
      subscribe: runtime.subscribePublicPageOffers,
      async open(key, target, intentId) {
        const next = await runtime.openPublicPageOffer(target, intentId);
        const id = next.created_id;
        if (id === null || next.view_keys[id] !== key || !next.retained_page_ids?.includes(id)) {
          throw new Error("Invalid retained browser tab");
        }
        setProjection(next);
        select(key, id);
      },
    },
    async open(key, target, intentId) {
      const next = await runtime.openDocument(target, intentId);
      const id = next.created_id;
      if (id === null || next.view_keys[id] !== key || next.document_tabs?.[id] === undefined) {
        throw new Error("Invalid local document tab");
      }
      setProjection(next);
      select(key, id);
    },
  }));

  useEffect(() => {
    if (!available || !browserVisible || closing) return;
    let mounted = true;
    let stop: (() => void) | undefined;
    if (nativeSession !== undefined) { setScopeReady(false); setProjection(null); setTabError(null); }
    const accept = (next: ChatBrowserProjection) => {
      if (mounted) { setProjection(next); setScopeReady(true); }
    };
    const report = () => {
      if (!mounted) return;
      if (nativeSession !== undefined) { setProjection(null); setScopeReady(false); }
      setTabError("会话浏览器暂不可用");
    };
    void runtime.subscribe(accept, nativeSession === undefined ? undefined : report).then((unsubscribe) => {
      if (mounted) stop = unsubscribe;
      else unsubscribe();
    }, report);
    void runtime.projection().then(accept, report);
    return () => {
      mounted = false;
      stop?.();
    };
  }, [available, browserVisible, closing, nativeSession, refresh, runtime]);

  useEffect(() => {
    const generation = ++lifetime.current;
    return () => {
      // A Strict Mode effect replay is not a page close.
      queueMicrotask(() => {
        if (generation === lifetime.current) void runtime.closePage().catch(() => undefined);
      });
    };
  }, [runtime]);

  async function requestClose(onClose: () => void) {
    if (closeInFlight.current) return;
    closeInFlight.current = true;
    setClosing(true);
    setCloseError(null);
    try {
      await runtime.closePage();
      onClose();
    } catch {
      setCloseError("有网页尚未关闭，请重试关闭对话页");
    } finally {
      closeInFlight.current = false;
    }
  }

  function select(key: string, id: string) {
    setSelection((current) => new Map(current).set(key, id));
  }

  async function create(key: string) {
    if (busy || closing) return;
    setBusy(true);
    setTabError(null);
    try {
      const next = await runtime.create(key);
      setProjection(next);
      if (next.created_id !== null) select(key, next.created_id);
    } catch (error) {
      if (nativeSession !== undefined && error instanceof DesktopRuntimeError && /[_.](scope_changed|context_changed|not_found|denied)$/u.test(error.code)) {
        setProjection(null); setScopeReady(false);
      }
      setTabError(operationError(error, "无法新建网页，请重试"));
    } finally {
      setBusy(false);
    }
  }

  const openLink: ConversationLinkOpen = async (session, url) => {
    const key = conversationSessionKey(session);
    if (!available || closing || (nativeSession === undefined ? session.authority !== "workbench" : key !== conversationSessionKey(nativeSession))) {
      throw new Error("Conversation browser scope mismatch");
    }
    setTabError(null);
    try {
      const next = await runtime.create(key, url);
      const id = next.created_id;
      if (id === null || next.view_keys[id] !== key) throw new Error("Invalid conversation browser tab");
      setProjection(next);
      select(key, id);
    } catch (error) {
      setTabError(operationError(error, "无法在侧栏打开网址"));
      throw error;
    }
  };

  async function closeTab(id: string) {
    if (busy || closing) return;
    setBusy(true);
    setTabError(null);
    try {
      setProjection(await runtime.closeTab(id));
    } catch {
      setTabError("网页尚未关闭，请重试");
    } finally {
      setBusy(false);
    }
  }

  async function keepReadyPage(key: string, id: string) {
    if (busy || closing) return;
    setBusy(true);
    setTabError(null);
    try {
      const next = await runtime.keepReadyPage(id);
      const kept = next.created_id;
      if (kept === null || next.view_keys[kept] !== key || !next.retained_page_ids?.includes(kept)) {
        throw new Error("Invalid retained browser tab");
      }
      setProjection(next);
      select(key, kept);
    } catch (error) {
      setTabError(operationError(error, "未能在侧栏保留此网页"));
    } finally {
      setBusy(false);
    }
  }

  const renderBrowser: ConversationBrowserRender = (session, active) => {
    const key = conversationSessionKey(session);
    if (!available || nativeSession !== undefined && key !== conversationSessionKey(nativeSession)) return <p>会话浏览器不可用</p>;
    const tabs = projection?.snapshot.instances.filter(
      (instance) => projection.view_keys[instance.browser_instance_id] === key,
    ) ?? [];
    const selected = tabs.find((instance) => instance.browser_instance_id === selection.get(key)) ?? tabs[0];
    const documentTitle = selected === undefined ? undefined : projection?.document_tabs?.[selected.browser_instance_id];
    const canKeep = selected !== undefined && projection?.tool_page_ids?.includes(selected.browser_instance_id);
    const retained = selected !== undefined && projection?.retained_page_ids?.includes(selected.browser_instance_id) === true;
    return <div className="chat-browser-workspace">
      <BrowserVisibilityObserver active={active} onChange={setBrowserVisible} />
      <div className="chat-browser-workspace__bar" aria-label="网页标签">
        <div className="chat-browser-workspace__tabs">
          {tabs.map(({ browser_instance_id: id, title }) => <div className="chat-browser-workspace__tab" key={id}>
            <button type="button" title={title} aria-pressed={selected?.browser_instance_id === id}
              onClick={() => select(key, id)}>{title}</button>
            <button type="button" title={"关闭 " + title} aria-label={"关闭 " + title}
              disabled={busy || closing} onClick={() => void closeTab(id)}><X size={13} /></button>
          </div>)}
        </div>
        {canKeep && selected !== undefined && projection !== null ? <button type="button" title="在侧栏保留网页" aria-label="在侧栏保留网页"
          disabled={busy || closing || !active || projection.used >= projection.capacity}
          onClick={() => void keepReadyPage(key, selected.browser_instance_id)}><Pin size={15} /></button> : null}
        <button type="button" title="新建网页" aria-label="新建网页"
          disabled={busy || closing || !active || (nativeSession === undefined ? projection !== null && projection.used >= projection.capacity : !scopeReady)}
          onClick={() => void create(key)}><Plus size={16} /></button>
        {projection !== null && <span aria-label="会话浏览器总用量">{projection.used}/{projection.capacity}</span>}
      </div>
      {tabError && <div className="chat-browser-workspace__error" role="alert">
        {tabError}
        {nativeSession !== undefined && !scopeReady ? <button type="button" className="unified-conversation__link"
          aria-label="重新读取会话浏览器" title="重新读取会话浏览器" onClick={() => setRefresh((value) => value + 1)}>
          <RefreshCw size={14} aria-hidden="true" />重试读取
        </button> : null}
      </div>}
      <div className="chat-browser-workspace__view">
        {selected && active && !closing ? <BrowserWindowView key={selected.browser_instance_id}
          browserInstanceId={selected.browser_instance_id} initialUrl={selected.current_url} runtime={runtime.surface} addressLocked={retained}
          {...(documentTitle === undefined ? {} : { document: { title: documentTitle,
            focus: () => runtime.focusDocument(selected.browser_instance_id) } })} />
          : <p className="chat-browser-workspace__empty"><Globe size={20} aria-hidden="true" />暂无网页</p>}
      </div>
    </div>;
  };

  return children({ renderBrowser, openLink: available && !closing ? openLink : null,
    closeError, requestClose, documents: available && !closing ? documents : null });
}

function BrowserVisibilityObserver({ active, onChange }: Readonly<{
  active: boolean;
  onChange: (visible: boolean) => void;
}>) {
  useEffect(() => {
    const update = () => onChange(active && document.visibilityState !== "hidden");
    document.addEventListener("visibilitychange", update);
    update();
    return () => { document.removeEventListener("visibilitychange", update); onChange(false); };
  }, [active, onChange]);
  return null;
}
