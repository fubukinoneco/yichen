import { ArrowRight, Check, MessageSquare, Plus, RefreshCw, X } from "lucide-react";
import { useId, useLayoutEffect, useRef, useState } from "react";
import { designConversationLimit } from "../../../platform/interactive-design-runtime.js";
import { INTERACTIVE_TITLE_LIMIT, validInteractiveTitle } from "../../../platform/interactive-conversation-runtime.js";
import type { DesignConversationDirectory } from "./use-design-conversations.js";

const listDate = new Intl.DateTimeFormat("zh-CN", { month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit" });

export function DesignConversationList({ directory, anchorId, active, onCollapse }: Readonly<{
  directory: DesignConversationDirectory; anchorId: string; active: boolean; onCollapse: (() => void) | undefined;
}>) {
  const heading = useRef<HTMLHeadingElement>(null);
  const input = useRef<HTMLInputElement>(null);
  const formId = useId();
  const [adding, setAdding] = useState(false);
  const [title, setTitle] = useState("");
  const pending = directory.pendingTitle;
  const showForm = adding || pending !== null;
  const name = pending ?? title;
  const busy = directory.operation !== null;
  const atLimit = (directory.sessions?.length ?? 0) >= designConversationLimit;
  const current = directory.session;

  useLayoutEffect(() => { heading.current?.focus({ preventScroll: true }); }, []);
  useLayoutEffect(() => { if (adding) input.current?.focus({ preventScroll: true }); }, [adding]);

  return <section className="design-chat" aria-label="课件对话列表" inert={!active}>
    <header className="design-chat__bar">
      {current !== null && <button type="button" className="interactive-session__control" aria-label="返回当前对话"
        title="返回当前对话" disabled={busy} onClick={() => void directory.select(current)}><ArrowRight size={16} aria-hidden="true" /></button>}
      <h2 ref={heading} tabIndex={-1}>对话列表</h2>
      <button type="button" className="interactive-session__control" title={atLimit ? "对话数量已达上限" : "新建对话"}
        aria-label="新建对话" aria-expanded={showForm} aria-controls={showForm ? formId : undefined}
        disabled={busy || atLimit || pending !== null} onClick={() => setAdding((value) => !value)}><Plus size={17} aria-hidden="true" /></button>
      <button type="button" className="interactive-session__control" aria-label="刷新对话列表" title="刷新对话列表"
        disabled={busy} onClick={directory.refresh}><RefreshCw size={15} aria-hidden="true" /></button>
      {onCollapse && <button type="button" className="interactive-session__control" aria-label="收起对话" title="收起对话"
        onClick={onCollapse}><X size={17} aria-hidden="true" /></button>}
    </header>
    <div className="design-chat__directory" aria-busy={busy}>
      {showForm && <form id={formId} aria-label="新建课件对话" onSubmit={(event) => {
        event.preventDefault();
        if (!busy && validInteractiveTitle(name) && (!atLimit || pending !== null)) void directory.create(name);
      }}>
        <label className="visually-hidden" htmlFor={`${formId}-name`}>对话名称</label>
        <input id={`${formId}-name`} ref={input} value={name} placeholder="对话名称" maxLength={INTERACTIVE_TITLE_LIMIT}
          disabled={busy} readOnly={pending !== null} onChange={(event) => setTitle(event.currentTarget.value)} />
        <button type="submit" className="interactive-session__control" disabled={busy || !validInteractiveTitle(name) || (atLimit && pending === null)}>
          {pending === null ? "创建" : "核对原请求"}
        </button>
      </form>}
      {directory.operation !== null && <p role="status">{directory.operation === "listing" ? "正在读取对话列表"
        : directory.operation === "opening" ? "正在打开对话" : "正在确认新建对话"}</p>}
      {directory.error !== null && <p role="alert">{directory.error}</p>}
      {pending !== null && directory.error === null && <p role="status">原新建结果尚未确认。</p>}
      {directory.sessions !== null && <ul aria-label="当前课件的对话">
        {directory.sessions.map((session) => {
          const id = session.session.conversation_id;
          const selected = id === current?.session.conversation_id;
          const updatedAt = new Date(session.updated_at_unix_ms);
          return <li key={id}><button type="button" className="design-chat__conversation-row" disabled={busy}
            aria-current={selected ? "true" : undefined} title={session.title} onClick={() => void directory.select(session)}>
            <MessageSquare size={15} aria-hidden="true" />
            <span className="design-chat__conversation-name"><strong>{session.title}</strong>
              {id === anchorId ? <small>初始对话</small> : Number.isFinite(updatedAt.getTime())
                ? <time dateTime={updatedAt.toISOString()}>{listDate.format(updatedAt)}</time> : null}
            </span>
            {selected && <Check size={14} aria-hidden="true" />}
          </button></li>;
        })}
      </ul>}
    </div>
  </section>;
}
