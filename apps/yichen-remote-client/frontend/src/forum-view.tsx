import { useEffect, useMemo, useState } from "react";
import { ArrowLeft, RefreshCw, Reply, Send, X } from "lucide-react";
import { errorText, type Posts, type Selection, type Threads, type Boards } from "./native.js";
import { createForumPort, type ForumPort } from "./forum-port.js";
import { MutationIntents, useMutationSnapshot } from "./mutation-intents.js";
import { selectionKey, type ForumDraft, type ForumDraftTarget, type SessionMutationIntents } from "./session-mutations.js";
import { ScopeFence } from "./scope-fence.mjs";

export function ForumView({ selection, owner, runtime }: { selection: Selection; owner: SessionMutationIntents; runtime?: ForumPort }) {
  const scope = selectionKey(selection);
  const port = useMemo(() => runtime ?? createForumPort(selection), [scope, runtime]);
  const snapshot = useMutationSnapshot(owner, scope);
  const fence = useMemo(() => new ScopeFence(), []);
  const [boards, setBoards] = useState<Boards["boards"]>([]);
  const [board, setBoard] = useState<string>();
  const [threads, setThreads] = useState<Threads | null>(null);
  const [posts, setPosts] = useState<Posts | null>(null);
  const [threadId, setThreadId] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const target: ForumDraftTarget | null = !board ? null : threadId ? { kind: "thread", boardId: board, threadId } : { kind: "board", boardId: board };
  const draft = target ? owner.forumDraft(scope, target) : null;
  const { title, body, replyToPostId } = draft ?? { title: "", body: "", replyToPostId: null };
  const reply = posts?.posts.find((post) => post.post_id === replyToPostId);
  useEffect(() => { if (snapshot.commitRevision > 0) { if (threadId) void loadPosts(threadId); else if (board) void loadThreads(board); } }, [snapshot.commitRevision]);

  async function loadBoards() {
    fence.retire(); const current = fence.capture();
    setBusy(true); setError(undefined); setBoards([]); setThreads(null); setPosts(null); setThreadId(null); setBoard(undefined);
    try { const result = await port.boards(); if (current()) setBoards(result.boards); }
    catch (error) { if (current()) setError(errorText(error)); }
    finally { if (current()) setBusy(false); }
  }
  useEffect(() => { void loadBoards(); return () => fence.retire(); }, []);

  async function loadThreads(boardId: string, more = false) {
    fence.retire(); const current = fence.capture(); const previous = threads;
    setBoard(boardId); setPosts(null); setThreadId(null); setBusy(true); setError(undefined); if (!more) setThreads(null);
    try { const result = await port.threads(boardId, more ? previous?.next_cursor ?? null : null);
      if (current()) setThreads({ ...result, threads: more ? [...(previous?.threads ?? []), ...result.threads] : result.threads });
    } catch (error) { if (current()) setError(errorText(error)); }
    finally { if (current()) setBusy(false); }
  }
  async function loadPosts(threadId: string, more = false) {
    fence.retire(); const current = fence.capture(); const previous = posts;
    setThreadId(threadId); setBusy(true); setError(undefined); if (!more) setPosts(null);
    try { const result = await port.posts(threadId, more ? previous?.next_cursor ?? null : null);
      if (current()) setPosts({ ...result, posts: more ? [...(previous?.posts ?? []), ...result.posts] : result.posts });
    } catch (error) { if (current()) setError(errorText(error)); }
    finally { if (current()) setBusy(false); }
  }

  function updateDraft(patch: Partial<Pick<ForumDraft, "title" | "body" | "replyToPostId">>) {
    if (!target) return;
    const latest = owner.forumDraft(scope, target) ?? { target, title: "", body: "", replyToPostId: null };
    try { owner.setForumDraft(scope, { ...latest, ...patch }); setError(undefined); }
    catch (error) { setError(errorText(error)); }
  }
  function submit() {
    if (busy || !draft?.body.trim() || (draft.target.kind === "board" && !draft.title.trim())) return;
    try {
      if (draft.target.kind === "thread") {
        const input = Object.freeze({ thread_id: draft.target.threadId, body_text: draft.body.trim(),
          parent_post_id: draft.replyToPostId, quote_post_id: draft.replyToPostId });
        owner.submitForum(scope, draft, `回复${posts?.thread.title ?? "当前主题"}：${input.body_text}`, (lease) => port.reply(input, lease));
      } else {
        const input = Object.freeze({ board_id: draft.target.boardId, title: draft.title.trim(), body_text: draft.body.trim(), tag_ids: Object.freeze([] as string[]) });
        owner.submitForum(scope, draft, `发布${input.title}：${input.body_text}`, (lease) => port.createThread(input, lease));
      }
      setError(undefined);
    } catch (error) { setError(errorText(error)); }
  }
  function restoreDraft(id: number) {
    try {
      const original = owner.restoreForumDraft(scope, id);
      setError(undefined);
      if (original.kind === "board") {
        if (board !== original.boardId || threadId !== null) void loadThreads(original.boardId);
      } else if (board !== original.boardId || threadId !== original.threadId) {
        if (board !== original.boardId) { setBoard(original.boardId); setThreads(null); }
        void loadPosts(original.threadId);
      }
    } catch (error) { setError(errorText(error)); }
  }
  function backToThreads() {
    if (board && threads === null) void loadThreads(board);
    else { fence.retire(); setPosts(null); setThreadId(null); }
  }
  return <main className="forum-view" aria-busy={busy}>
    <header className="section-heading"><h1>论坛</h1><button type="button" aria-label="刷新论坛" title="刷新论坛" disabled={busy} onClick={() => void loadBoards()}><RefreshCw size={16} /></button></header>
    {error && <p role="alert" className="error">{error}</p>}
    <nav className="boards" aria-label="论坛分区">{boards.map((item) => <button key={item.board_id} type="button" aria-current={board === item.board_id ? "true" : undefined}
      disabled={busy} onClick={() => void loadThreads(item.board_id)}>{item.display_name}</button>)}</nav>
    {busy && <p role="status">正在读取</p>}
    {!busy && !boards.length && !error && <p>暂无可访问分区。</p>}
    {posts ? <article className="thread-detail">
      <button type="button" disabled={busy} onClick={backToThreads}><ArrowLeft size={16} />返回主题列表</button>
      <h2>{posts.thread.title}</h2>
      {posts.posts.map((post) => <section key={post.post_id} className="post"><header><strong>{post.author_display_name}</strong><time>{new Date(post.created_at_unix_ms).toLocaleString()}</time></header>
        <p className="post-body">{post.body_text}</p>
        <button type="button" onClick={() => updateDraft({ replyToPostId: post.post_id })}><Reply size={15} />回复</button>
        {post.resource_quotes.map((quote, index) => <blockquote key={index}><strong>{quote.title}</strong><p>{quote.summary}</p><small>{quote.cited_location}</small></blockquote>)}
      </section>)}
      {posts.has_more_posts && <button type="button" disabled={busy} onClick={() => void loadPosts(posts.thread.thread_id, true)}>读取后续回复</button>}
    </article> : threadId ? !busy && <button type="button" onClick={backToThreads}><ArrowLeft size={16} />返回主题列表</button> : threads && <section className="thread-list" aria-label="主题列表">
      {threads.threads.map((thread) => <button key={thread.thread_id} type="button" disabled={busy} onClick={() => void loadPosts(thread.thread_id)}>
        <strong>{thread.title}</strong><span>{thread.author_display_name} · {thread.reply_count} 回复</span>
      </button>)}
      {!threads.threads.length && !busy && <p>此分区暂无主题。</p>}
      {threads.has_more_threads && board && <button type="button" disabled={busy} onClick={() => void loadThreads(board, true)}>读取更多主题</button>}
    </section>}
    <MutationIntents owner={owner} scope={scope} category="forum" restoreDraft={restoreDraft} />
    {target && <form className="forum-composer" onSubmit={(event) => { event.preventDefault(); submit(); }}>
      {!threadId && <label>主题<input value={title} maxLength={120} onChange={(event) => updateDraft({ title: event.target.value })} /></label>}
      {replyToPostId !== null && <div className="reply-context"><span>{reply ? `回复${reply.author_display_name}：${reply.body_text}` : "回复原帖"}</span><button type="button" aria-label="取消回复" title="取消回复" onClick={() => updateDraft({ replyToPostId: null })}><X size={15} /></button></div>}
      <label htmlFor="forum-body">{threadId ? "回复内容" : "正文"}</label><textarea id="forum-body" value={body} maxLength={20000} rows={5} onChange={(event) => updateDraft({ body: event.target.value })} />
      <button type="submit" className="primary" disabled={busy || !body.trim() || (!threadId && !title.trim())}><Send size={16} />{threadId ? "回复" : "发布主题"}</button>
    </form>}
  </main>;
}
