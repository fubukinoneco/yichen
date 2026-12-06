import { Archive, ArrowLeft, Bot, ChevronDown, ChevronRight, Layers, MessageSquare, PanelRight, Pencil, Plus, RefreshCw } from "lucide-react";
import { type CSSProperties, type FormEvent, type ReactNode, useEffect, useRef, useState, useSyncExternalStore } from "react";
import { WorkbenchAgentsPanel } from "../../components/terminal/workbench-agents-panel.js";
import {
  checkedConversationSessionReceipt, conversationSessionErrorText, conversationSessionKey,
  conversationSessionMutationId, conversationSessionResultUnknown, conversationTargetKey, validConversationSessionTitle,
  type ConversationDirectoryPort, type ConversationSessionMutation, type ConversationSessionRef,
  type ConversationSessionSummary, type ConversationSessionTarget,
} from "../../platform/conversation-session-runtime.js";
import { ConversationInspector, useConversationInspector } from "./conversation-inspector.js";

export type UnifiedConversationSource = Readonly<{
  id: string;
  authority: ConversationSessionRef["authority"];
  workspaceId: string;
  label: string;
  port: ConversationDirectoryPort;
  targets: readonly Readonly<{ target: ConversationSessionTarget; name: string; context?: string }> [];
}>;

export type RenderEmbeddedConversationSessions = (input: Readonly<{
  active: boolean;
  authority: ConversationSessionRef["authority"];
  workspaceId: string;
  target: ConversationSessionTarget;
  name: string;
  port: ConversationDirectoryPort;
  renderSession: (summary: ConversationSessionSummary, active: boolean) => ReactNode;
}>) => ReactNode;

type Directory = Readonly<{ sessions: readonly ConversationSessionSummary[]; cursor: string | null; loading: boolean; error: string | null }>;
type SessionDialog = Readonly<{ kind: "create" | "rename" | "close"; source: UnifiedConversationSource; target: ConversationSessionTarget; summary?: ConversationSessionSummary }>;
type PendingMutation = Readonly<{ modal: Omit<SessionDialog, "source">; sourceId: string; title: string; operation: ConversationSessionMutation; running: boolean }>;
export function createSessionMutationLedger() {
  let value: PendingMutation | null = null;
  const listeners = new Set<() => void>();
  return {
    read: () => value,
    subscribe: (listener: () => void) => { listeners.add(listener); return () => { listeners.delete(listener); }; },
    write: (next: PendingMutation | null) => { value = next; for (const listener of listeners) listener(); },
  };
}
const emptyDirectory: Directory = { sessions: [], cursor: null, loading: true, error: null };

export function UnifiedConversation({
  active, fullPage, embedded = false, sources, sourceStatus, selected, onSelect, directoryEpoch, nativeDirectoryReady = false, mutationLedger, renderSession, renderBrowser, renderFiles, renderShared,
}: Readonly<{
  active: boolean;
  fullPage: boolean;
  embedded?: boolean;
  sources: readonly UnifiedConversationSource[];
  sourceStatus?: string | undefined;
  selected: ConversationSessionRef | null;
  onSelect: (session: ConversationSessionRef | null) => void;
  directoryEpoch?: number | undefined;
  nativeDirectoryReady?: boolean;
  mutationLedger: ReturnType<typeof createSessionMutationLedger>;
  renderSession: (summary: ConversationSessionSummary, active: boolean) => ReactNode;
  renderBrowser?: ((session: ConversationSessionRef, active: boolean) => ReactNode) | undefined;
  renderFiles?: ((session: ConversationSessionRef, active: boolean) => ReactNode) | undefined;
  renderShared?: ((active: boolean) => ReactNode) | undefined;
}>) {
  const root = useRef<HTMLElement>(null);
  const dialog = useRef<HTMLDialogElement>(null);
  const [directories, setDirectories] = useState<Readonly<Record<string, Directory>>>({});
  const [retained, setRetained] = useState<ConversationSessionSummary | null>(null);
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(new Set());
  const [directoryState, setDirectoryState] = useState<"open" | "closed">("open");
  const [detail, setDetail] = useState(selected !== null);
  const [shared, setShared] = useState(false);
  const inspector = useConversationInspector(root, fullPage, 256 + 420, 1000, 670);
  const [modal, setModal] = useState<SessionDialog | null>(null);
  const [title, setTitle] = useState("");
  const [mutationError, setMutationError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [uncertain, setUncertain] = useState(false);
  const pending = useSyncExternalStore(mutationLedger.subscribe, mutationLedger.read, mutationLedger.read);
  const operation = useRef<ConversationSessionMutation | null>(null);
  const reads = useRef(new Map<string, number>());
  const alive = useRef(true);
  const mutationActive = useRef(false);
  const directoryEpochRef = useRef(directoryState);
  const lastDirectoryRead = useRef<{
    state: typeof directoryState;
    sources: typeof sources;
    epoch: typeof directoryEpoch;
    nativeReady: boolean;
  } | null>(null);
  const selectedKey = selected === null ? null : conversationSessionKey(selected);
  const selectedSummary = selectedKey === null ? null : Object.values(directories).flatMap((page) => page.sessions)
    .find((entry) => conversationSessionKey(entry.session) === selectedKey) ??
    (retained && conversationSessionKey(retained.session) === selectedKey ? retained : null);
  const selectedSource = selectedSummary && sources.find((source) => source.authority === selectedSummary.session.authority && source.workspaceId === selectedSummary.session.source_workspace_id &&
    (!embedded || source.targets.some((entry) => conversationTargetKey(entry.target) === conversationTargetKey(selectedSummary.target))));
  const summary = embedded && !selectedSource ? null : selectedSummary;
  const pendingSource = pending && sources.find((source) => source.id === pending.sourceId &&
    (!embedded || source.targets.some((entry) => conversationTargetKey(entry.target) === conversationTargetKey(pending.modal.target))));

  useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; reads.current.clear(); lastDirectoryRead.current = null; };
  }, []);

  useEffect(() => {
    if (embedded && selectedKey !== null) setDetail(true);
  }, [embedded, selectedKey]);

  async function read(source: UnifiedConversationSource, append: string | null = null) {
    const state = directoryState;
    const ticket = (reads.current.get(source.id) ?? 0) + 1;
    reads.current.set(source.id, ticket);
    const current = () => alive.current && reads.current.get(source.id) === ticket && directoryEpochRef.current === state;
    setDirectories((previous) => ({ ...previous, [source.id]: { ...(append ? previous[source.id] ?? emptyDirectory : emptyDirectory), loading: true, error: null } }));
    try {
      const page = await source.port.list({ state, cursor: append });
      if (!current()) return;
      if (page.sessions.some((entry) => entry.session.authority !== source.authority || entry.session.source_workspace_id !== source.workspaceId || entry.state !== state)) {
        throw new Error("Conversation directory scope mismatch");
      }
      setDirectories((previous) => {
        const entries = new Map((append ? previous[source.id]?.sessions ?? [] : []).map((entry) => [conversationSessionKey(entry.session), entry]));
        for (const entry of page.sessions) entries.set(conversationSessionKey(entry.session), entry);
        return { ...previous, [source.id]: { sessions: [...entries.values()], cursor: page.next_cursor, loading: false, error: null } };
      });
    } catch (cause) {
      if (current()) setDirectories((previous) => ({ ...previous, [source.id]: { ...(previous[source.id] ?? emptyDirectory), loading: false, error: conversationSessionErrorText(cause) } }));
    }
  }
  useEffect(() => {
    directoryEpochRef.current = directoryState;
    const previous = lastDirectoryRead.current;
    lastDirectoryRead.current = active ? { state: directoryState, sources, epoch: directoryEpoch, nativeReady: nativeDirectoryReady } : null;
    if (!active) return;
    const reloadAll = previous === null || previous.state !== directoryState || previous.sources !== sources || previous.epoch !== directoryEpoch;
    // A startup rejection must not stick after this owner's native runtime becomes ready.
    const reloadNative = nativeDirectoryReady && !previous?.nativeReady;
    for (const source of sources) {
      if (reloadAll || (reloadNative && source.authority === "native")) void read(source);
    }
  }, [active, directoryState, sources, directoryEpoch, nativeDirectoryReady]);

  useEffect(() => {
    if (modal === null) return;
    const element = dialog.current;
    element?.showModal();
    return () => { if (element?.open) element.close(); };
  }, [modal]);

  function select(entry: ConversationSessionSummary) {
    setRetained(entry);
    onSelect(entry.session);
    setDetail(true);
    setShared(false);
  }
  function openModal(next: SessionDialog) {
    if (pending !== null) return;
    operation.current = null;
    setTitle(next.summary?.title ?? "");
    setUncertain(false);
    setMutationError(null);
    setModal(next);
  }
  function resumeMutation() {
    if (!pending || pending.running) return;
    if (!pendingSource) return;
    operation.current = pending.operation;
    setTitle(pending.title);
    setUncertain(true);
    setMutationError("操作结果未确认，请核对原操作。");
    setModal({ ...pending.modal, source: pendingSource });
  }
  async function submit(event: FormEvent) {
    event.preventDefault();
    const unresolved = mutationLedger.read();
    if (modal === null || mutationActive.current || unresolved?.running || (unresolved !== null && operation.current !== unresolved.operation) || (modal.kind !== "close" && !validConversationSessionTitle(title))) return;
    const { source, target, summary: old } = modal;
    const mutationId = conversationSessionMutationId();
    const next: ConversationSessionMutation | null = operation.current ?? (modal.kind === "create" ? {
      kind: "create", request: { mutation_id: mutationId, target, title: title.trim() },
    } : modal.kind === "rename" && old ? {
      kind: "rename", request: { mutation_id: mutationId, session: old.session, expected_revision: old.revision, title: title.trim() },
    } : old ? {
      kind: "close", request: { mutation_id: mutationId, session: old.session, expected_revision: old.revision },
    } : null);
    if (next === null) return;
    operation.current = next;
    const { source: _source, ...modalData } = modal;
    const lease = { modal: modalData, sourceId: source.id, title, operation: next, running: true };
    mutationLedger.write(lease);
    mutationActive.current = true;
    setBusy(true);
    setMutationError(null);
    try {
      const entry = checkedConversationSessionReceipt(next, await source.port.mutate(next));
      if (entry.session.authority !== source.authority || entry.session.source_workspace_id !== source.workspaceId) throw new Error("Conversation receipt scope mismatch");
      if (mutationLedger.read() === lease) mutationLedger.write(null);
      if (!alive.current) return;
      reads.current.set(source.id, (reads.current.get(source.id) ?? 0) + 1);
      setDirectories((previous) => {
        const page = previous[source.id] ?? emptyDirectory;
        const sessions = page.sessions.filter((item) => conversationSessionKey(item.session) !== conversationSessionKey(entry.session));
        return { ...previous, [source.id]: { ...page, loading: false, sessions: entry.state === directoryState ? [entry, ...sessions] : sessions } };
      });
      if (next.kind === "create") select(entry);
      else if (conversationSessionKey(entry.session) === selectedKey) setRetained(entry);
      setModal(null);
    } catch (cause) {
      const unknown = conversationSessionResultUnknown(cause);
      if (mutationLedger.read() === lease) mutationLedger.write(unknown ? { ...lease, running: false } : null);
      if (!alive.current) return;
      if (!unknown) operation.current = null;
      setUncertain(unknown);
      setMutationError(unknown ? "操作结果未确认。请核对原操作，不要重复新建。" : conversationSessionErrorText(cause));
    } finally {
      mutationActive.current = false;
      if (alive.current) setBusy(false);
    }
  }

  const showDetail = (fullPage && !inspector.single) || (detail && (!embedded || summary !== null)) || shared;
  const DetailPanel = embedded ? "div" : "main";
  const showInspector = inspector.open && !shared && showDetail;
  const back = !fullPage || inspector.single || shared ? <button type="button" className="unified-conversation__back"
    onClick={() => { setDetail(false); setShared(false); }}><ArrowLeft size={16} aria-hidden="true" />返回会话列表</button> : null;
  return <section ref={root} className="unified-conversation" data-full={fullPage} data-embedded={embedded ? "true" : undefined} data-detail={showDetail}
    data-compact={inspector.compact} data-single={inspector.single} data-inspector={showInspector}
    style={{ "--unified-right-width": `${inspector.width}px` } as CSSProperties} aria-label="AI 对话">
    <nav className="unified-conversation__nav" aria-label="会话列表">
      <header className="unified-conversation__bar"><h2>会话</h2><div className="unified-conversation__actions">
        <button type="button" title="刷新会话" aria-label="刷新会话" onClick={() => sources.forEach((source) => void read(source))}><RefreshCw size={16} /></button>
        <button type="button" title="显示已关闭会话" aria-label="显示已关闭会话" aria-pressed={directoryState === "closed"} onClick={() => setDirectoryState((value) => value === "open" ? "closed" : "open")}><Archive size={16} /></button>
      </div></header>
      <div className="unified-conversation__list">
        {sourceStatus ? <p className="unified-conversation__status" role="status">{sourceStatus}</p> : null}
        {pending !== null && <button type="button" className="unified-conversation__link" disabled={pending.running || !pendingSource} onClick={resumeMutation}>{pending.running ? "正在提交会话操作" : "核对未确认的会话操作"}</button>}
        {directoryState === "closed" ? <p className="unified-conversation__status">已关闭会话</p> : null}
        {sources.map((source) => {
          const page = directories[source.id] ?? emptyDirectory;
          const workbench = source.authority === "workbench";
          return <section className="unified-conversation__group" key={source.id}>
            <h3>{workbench ? <Layers size={15} /> : <Bot size={15} />}{source.label}</h3>
            {source.targets.map(({ target, name, context }) => {
              const targetKey = conversationTargetKey(target);
              const key = `${source.id}:${targetKey}`;
              const open = !expanded.has(key);
              const sessions = page.sessions.filter((entry) => conversationTargetKey(entry.target) === targetKey);
              return <div key={key}>
                <div className="unified-conversation__target">
                  <button type="button" aria-expanded={open} title={name} onClick={() => setExpanded((current) => {
                    const next = new Set(current); if (open) next.add(key); else next.delete(key); return next;
                  })}>{open ? <ChevronDown size={14} /> : <ChevronRight size={14} />}<span>{name}</span>{context && <small>{context}</small>}</button>
                  {directoryState === "open" ? <button type="button" disabled={pending !== null} title={`新建会话：${name}`} aria-label={`新建会话：${name}`} onClick={() => openModal({ kind: "create", source, target })}><Plus size={16} /></button> : null}
                </div>
                {open ? <div className="unified-conversation__rows">
                  {sessions.map((entry) => {
                    const key = conversationSessionKey(entry.session);
                    const row = <button type="button" key={key} title={entry.title} aria-current={selectedKey === key && !shared ? "true" : undefined}
                      onClick={() => select(entry)}><MessageSquare size={14} /><span>{entry.title}</span></button>;
                    if (!embedded) return row;
                    return <div className="unified-conversation__session-row" key={key}>
                      {row}
                      {entry.capabilities.rename && <button type="button" disabled={pending !== null} title="重命名会话" aria-label={`重命名会话：${entry.title}`}
                        onClick={() => openModal({ kind: "rename", source, target, summary: entry })}><Pencil size={14} /></button>}
                      {entry.capabilities.close && <button type="button" disabled={pending !== null} title="关闭会话" aria-label={`关闭会话：${entry.title}`}
                        onClick={() => openModal({ kind: "close", source, target, summary: entry })}><Archive size={14} /></button>}
                    </div>;
                  })}
                  {!page.loading && !page.error && sessions.length === 0 ? <p className="unified-conversation__status">暂无会话</p> : null}
                </div> : null}
              </div>;
            })}
            {page.loading ? <p className="unified-conversation__status" role="status">正在读取会话</p> : null}
            {page.error ? <p className="unified-conversation__status" role="alert">{page.error}</p> : null}
            {page.cursor !== null ? <button type="button" className="unified-conversation__link" disabled={page.loading} onClick={() => void read(source, page.cursor)}>加载更多</button> : null}
          </section>;
        })}
        {renderShared && <button type="button" className="unified-conversation__link" onClick={() => setShared(true)}>公屏、群组与联系人</button>}
      </div>
    </nav>
    <DetailPanel className="unified-conversation__main">
      {embedded ? <header className="unified-conversation__bar unified-conversation__session-header">{back}</header> :
        <header className="unified-conversation__bar">
        <div className="unified-conversation__leading">{back}
          <div className="unified-conversation__heading"><h2 title={summary?.title}>{shared ? "工作区对话" : summary?.title ?? "AI 对话"}</h2>
            {!shared && summary && <small>{selectedSource?.targets.find((entry) => conversationTargetKey(entry.target) === conversationTargetKey(summary.target))?.name ?? selectedSource?.label}{summary.state === "closed" ? " · 已关闭" : ""}</small>}</div>
        </div>
        <div className="unified-conversation__actions">
          {!shared && selectedSource && summary && summary.capabilities.rename && <button type="button" disabled={pending !== null} onClick={() => openModal({ kind: "rename", source: selectedSource, target: summary.target, summary })}>重命名</button>}
          {!shared && selectedSource && summary && summary.capabilities.close && <button type="button" disabled={pending !== null} title="关闭会话" aria-label="关闭会话" onClick={() => openModal({ kind: "close", source: selectedSource, target: summary.target, summary })}><Archive size={16} /></button>}
          {fullPage && !shared && <button type="button" title="会话侧栏" aria-label="会话侧栏" aria-pressed={inspector.open} onClick={inspector.toggle}><PanelRight size={17} /></button>}
        </div>
      </header>}
      <div className="unified-conversation__body">
        {shared ? renderShared?.(active) : summary && (!embedded || (active && showDetail)) ? renderSession(summary, active && showDetail) : <p className="unified-conversation__empty">选择一个会话</p>}
      </div>
    </DetailPanel>
    {fullPage ? <ConversationInspector root={root} layout={inspector} visible={showInspector} render={(view) =>
      view === "info" ? <>
        <section><h3>会话信息</h3>{summary ? <dl><dt>名称</dt><dd>{summary.title}</dd><dt>状态</dt><dd>{summary.state === "closed" ? "已关闭" : "打开"}</dd></dl> : <p>未选择会话</p>}</section>
        {active && <section><h3>工作台活动 · 全局</h3><WorkbenchAgentsPanel compact /></section>}
      </> : summary === null ? <p>未选择会话</p>
        : view === "files" ? renderFiles?.(summary.session, active) ?? <p>会话文件不可用</p>
          : renderBrowser?.(summary.session, active) ?? <p>会话浏览器不可用</p>
    } /> : null}
    {modal && <dialog ref={dialog} className="unified-conversation__dialog" aria-label={modal.kind === "close" ? "关闭会话" : "会话名称"}
      onCancel={(event) => { event.preventDefault(); if (!busy) setModal(null); }}>
      <form onSubmit={(event) => void submit(event)}>
        <h3>{modal.kind === "close" ? "关闭会话？" : modal.kind === "create" ? "新建会话" : "重命名会话"}</h3>
        {modal.kind === "close" ? <p>「{modal.summary?.title}」将从活动列表移除。历史与已接受的任务仍保留。</p> :
          <label>会话名称<input autoFocus value={title} required disabled={busy || uncertain} onChange={(event) => setTitle(event.currentTarget.value)} /></label>}
        {mutationError && <p role="alert">{mutationError}</p>}
        <div className="unified-conversation__actions"><button type="button" disabled={busy} onClick={() => setModal(null)}>{uncertain ? "稍后核对" : "取消"}</button>
          <button type="submit" disabled={busy || (modal.kind !== "close" && !validConversationSessionTitle(title))}>{busy ? "处理中" : uncertain ? "核对原操作" : modal.kind === "close" ? "关闭会话" : "保存"}</button></div>
      </form>
    </dialog>}
  </section>;
}
