import { useEffect, useMemo, useRef, useState } from "react";
import { CheckCheck, RefreshCw, Reply, Send, X } from "lucide-react";
import type { ServerConversationDirectoryPage, ServerConversationMessage, ServerConversationMessagePage,
  ServerConversationMessageTarget, ServerConversationThreadPage, ServerConversationThreadSummary } from "../../../../.tmp/yichen-contracts/index.js";
import { createConversationPort, type ConversationPort } from "./conversation-port.js";
import { errorText, type Selection } from "./native.js";
import { MutationIntents, useMutationSnapshot } from "./mutation-intents.js";
import { selectionKey, type SessionMutationIntents } from "./session-mutations.js";
import { ScopeFence } from "./scope-fence.mjs";

interface Target { key: string; name: string; target: ServerConversationMessageTarget; threadId: string | null }
const PUBLIC: Target = { key: "public", name: "公屏", target: { kind: "public_room" }, threadId: null };

function threadTarget(thread: ServerConversationThreadSummary): Target {
  return { key: thread.kind === "public_room" ? "public" : thread.kind === "direct" ? `member:${thread.peer_member_id}` : `group:${thread.thread_id}`,
    name: thread.display_name, threadId: thread.thread_id,
    target: thread.kind === "public_room" ? { kind: "public_room" } : thread.kind === "direct" ? { kind: "direct_member", member_id: thread.peer_member_id! }
      : { kind: "group", thread_id: thread.thread_id } };
}

export function ConversationView({ selection, owner, runtime }: { selection: Selection; owner: SessionMutationIntents; runtime?: ConversationPort }) {
  const scope = selectionKey(selection);
  const port = useMemo(() => runtime ?? createConversationPort(selection), [scope, runtime]);
  const fence = useMemo(() => new ScopeFence(), []);
  const snapshot = useMutationSnapshot(owner, scope);
  const [directory, setDirectory] = useState<ServerConversationDirectoryPage | null>(null);
  const [threads, setThreads] = useState<ServerConversationThreadPage | null>(null);
  const [target, setTarget] = useState<Target>(PUBLIC);
  const [page, setPage] = useState<ServerConversationMessagePage | null>(null);
  const [draft, setDraft] = useState(() => owner.draft(scope, PUBLIC.key));
  const [reply, setReply] = useState<ServerConversationMessage | null>(null);
  const [loading, setLoading] = useState(false);
  const [historyLoading, setHistoryLoading] = useState(false);
  const [error, setError] = useState<string>();
  const navigationPending = useRef(false);
  const historyPending = useRef(false);
  const historyFollowup = useRef<(() => boolean) | null>(null);
  const olderPage = useRef(false);
  const targetRef = useRef(target); targetRef.current = target;
  const historyVersion = useRef(0);

  function choose(next: Target) {
    historyVersion.current += 1;
    olderPage.current = false;
    setHistoryLoading(Boolean(next.threadId));
    setTarget(next); setPage(null); setReply(null); setError(undefined);
    setDraft(owner.draft(scope, next.key));
  }

  async function loadNavigation(moreDirectory = false, moreThreads = false) {
    if (navigationPending.current) return;
    navigationPending.current = true; const current = fence.capture();
    setLoading(true); setError(undefined);
    try {
      const members = await port.directory(selection.workspace_id, { afterMemberId: moreDirectory ? directory?.next_after_member_id : null });
      const conversations = await port.threads(selection.workspace_id, moreThreads && threads?.next_before_thread_id ? {
        snapshotWorkspaceEventSequence: threads.snapshot_workspace_event_sequence,
        beforeWorkspaceEventSequence: threads.next_before_workspace_event_sequence,
        beforeThreadId: threads.next_before_thread_id,
      } : {});
      if (!current()) return;
      setDirectory({ ...members, members: moreDirectory ? [...(directory?.members ?? []), ...members.members] : members.members });
      setThreads({ ...conversations, threads: moreThreads ? [...(threads?.threads ?? []), ...conversations.threads] : conversations.threads });
      const existing = conversations.threads.find((thread) => threadTarget(thread).key === targetRef.current.key);
      if (existing) setTarget(threadTarget(existing));
    } catch (error) { if (current()) setError(errorText(error)); }
    finally { navigationPending.current = false; if (current()) setLoading(false); }
  }

  async function loadHistory(more = false) {
    if (!targetRef.current.threadId) return;
    if (historyPending.current) {
      if (!more) { historyFollowup.current = fence.capture(); setHistoryLoading(true); }
      return;
    }
    historyPending.current = true;
    setHistoryLoading(true);
    const requested = targetRef.current; const version = historyVersion.current; const current = fence.capture();
    const previous = page;
    try {
      const result = await port.messages(selection.workspace_id, requested.threadId!, { beforeThreadSequence: more ? previous?.next_before_thread_sequence : null });
      if (current() && version === historyVersion.current && targetRef.current.key === requested.key) {
        olderPage.current = more;
        setPage(result);
      }
    } catch (error) { if (current() && version === historyVersion.current) setError(errorText(error)); }
    finally {
      historyPending.current = false;
      const followup = historyFollowup.current; historyFollowup.current = null;
      if (followup?.()) void loadHistory();
      else if (current() && version === historyVersion.current) setHistoryLoading(false);
    }
  }

  useEffect(() => { void loadNavigation(); return () => { fence.retire(); historyVersion.current += 1; }; }, [port]);
  useEffect(() => {
    setPage(null); void loadHistory();
    const timer = setInterval(() => { if (!olderPage.current && document.visibilityState === "visible") void loadHistory(); }, 5000);
    return () => { clearInterval(timer); historyVersion.current += 1; };
  }, [port, target.key, target.threadId]);
  useEffect(() => { if (snapshot.commitRevision > 0) { void loadNavigation(); void loadHistory(); } }, [snapshot.commitRevision]);

  function updateDraft(value: string) {
    try { owner.setDraft(scope, target.key, value); setDraft(value); }
    catch (error) { setError(errorText(error)); }
  }

  function send() {
    if (!draft.trim()) return;
    const input = Object.freeze({ target: Object.freeze({ ...target.target }), replyToMessageId: reply?.message_id ?? null, bodyText: draft.trim() });
    try {
      owner.submit(scope, "conversation", `发送到${target.name}：${input.bodyText}`, (lease) => port.sendMessage(selection.workspace_id, input, lease));
      owner.setDraft(scope, target.key, ""); setDraft(""); setReply(null); setError(undefined);
    } catch (error) { setError(errorText(error)); }
  }

  function markRead() {
    const threadId = target.threadId; const sequence = page?.messages.at(-1)?.thread_sequence;
    if (!threadId || !sequence) return;
    try { owner.submit(scope, "conversation", `标记${target.name}为已读`, (lease) => port.markRead(selection.workspace_id, threadId, sequence, lease)); }
    catch (error) { setError(errorText(error)); }
  }

  const active = threads?.threads.find((thread) => thread.thread_id === target.threadId);
  return <main className="conversation-view">
    <header className="section-heading"><h1>对话</h1><button type="button" aria-label="刷新对话" title="刷新对话" disabled={loading || historyLoading} onClick={() => { void loadNavigation(); void loadHistory(); }}><RefreshCw size={16} /></button></header>
    {error && <p role="alert" className="error">{error}</p>}
    <div className="conversation-layout">
      <aside className="conversation-directory" aria-label="会话与成员">
        <button type="button" aria-current={target.key === "public" ? "true" : undefined} onClick={() => choose(threads?.threads.find((thread) => thread.kind === "public_room") ? threadTarget(threads.threads.find((thread) => thread.kind === "public_room")!) : PUBLIC)}>公屏</button>
        {threads?.threads.filter((thread) => thread.kind !== "public_room").map((thread) => <button type="button" key={thread.thread_id} aria-current={target.threadId === thread.thread_id ? "true" : undefined} onClick={() => choose(threadTarget(thread))}><span>{thread.display_name}</span>{thread.unread_count > 0 && <small>{thread.unread_count} 条未读</small>}</button>)}
        {threads?.next_before_thread_id && <button type="button" disabled={loading} onClick={() => void loadNavigation(false, true)}>更多会话</button>}
        <h2>成员</h2>
        {directory?.members.filter((member) => !member.is_self).map((member) => <button type="button" key={member.member_id} aria-current={target.key === `member:${member.member_id}` ? "true" : undefined} onClick={() => {
          const existing = threads?.threads.find((thread) => thread.peer_member_id === member.member_id);
          choose(existing ? threadTarget(existing) : { key: `member:${member.member_id}`, name: member.display_name, target: { kind: "direct_member", member_id: member.member_id }, threadId: null });
        }}><span>{member.display_name}</span><small>{member.role_label}</small></button>)}
        {directory?.next_after_member_id && <button type="button" disabled={loading} onClick={() => void loadNavigation(true, false)}>更多成员</button>}
        {loading && <p role="status">正在读取</p>}
      </aside>
      <section className="conversation-thread" aria-label={target.name}>
        <header className="section-heading"><h2>{target.name}</h2><div className="command-row">{active && <span>{active.unread_count} 条未读</span>}<button type="button" aria-label="标记已读" title="标记当前已显示的消息为已读" disabled={!page?.messages.length} onClick={markRead}><CheckCheck size={16} /></button></div></header>
        <div className="command-row">{page?.next_before_thread_sequence && <button type="button" disabled={historyLoading} onClick={() => void loadHistory(true)}>更早消息</button>}
          {olderPage.current && <button type="button" disabled={historyLoading} onClick={() => void loadHistory()}>返回最新消息</button>}</div>
        <div className="conversation-history" role="log" aria-live="polite">
          {page?.messages.map((message) => <article className="conversation-message" key={message.message_id}><header><strong>{message.author_display_name}</strong><span>{message.author_role_label}</span><time>{new Date(message.created_at_unix_ms).toLocaleString()}</time><button type="button" aria-label={`回复${message.author_display_name}`} title="回复此消息" onClick={() => setReply(message)}><Reply size={14} /></button></header><p className="post-body">{message.body_text}</p></article>)}
          {historyLoading && <p role="status">正在读取消息</p>}
          {!page?.messages.length && !loading && !historyLoading && <p className="empty-state">暂无消息。</p>}
        </div>
        <MutationIntents owner={owner} scope={scope} category="conversation" />
        <form className="message-composer" onSubmit={(event) => { event.preventDefault(); send(); }}>
          {reply && <div className="reply-context"><span>回复{reply.author_display_name}：{reply.body_text}</span><button type="button" aria-label="取消回复" title="取消回复" onClick={() => setReply(null)}><X size={15} /></button></div>}
          <label htmlFor="conversation-message">消息</label><textarea id="conversation-message" value={draft} maxLength={4000} rows={3} onChange={(event) => updateDraft(event.target.value)} />
          <button type="submit" className="primary" disabled={!draft.trim()}><Send size={16} />发送</button>
        </form>
      </section>
    </div>
  </main>;
}
