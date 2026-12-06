import { File, RefreshCw } from "lucide-react";
import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";
import { conversationFileSize } from "../../ai/conversation-content.js";
import { ConversationFileTarget } from "../../ai/conversation-targets.js";
import type { InteractiveAttachment, InteractiveAttachmentRuntime } from "../../platform/interactive-attachment-runtime.js";
import type { InteractiveConversationRef } from "../../platform/interactive-conversation-runtime.js";
import { ConversationBoundedPreview } from "./conversation-bounded-preview.js";
import { interactiveErrorCode, type InteractiveSessionState } from "./interactive-session-state.js";

export function InteractiveAttachmentFiles({ runtime, scope, state, requested }: Readonly<{
  runtime: InteractiveAttachmentRuntime; scope: InteractiveConversationRef; state: InteractiveSessionState;
  requested: Readonly<{ id: string; stamp: number; onDisplay?: (loaded: boolean) => void }> | null;
}>) {
  const draft = useSyncExternalStore(state.subscribe, state.read, state.read).attachments;
  const [pageRows, setRows] = useState<readonly InteractiveAttachment[]>([]);
  const [pageRevision, setPageRevision] = useState<number | null>(null);
  const rows = pageRevision === draft.revision ? pageRows : [];
  const [cursor, setCursor] = useState<string | null>(null);
  const selected = draft.previewId;
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [refresh, setRefresh] = useState(0);
  const generation = useRef(0);

  async function load(after: string | null) {
    const ticket = ++generation.current;
    const attachmentRevision = state.read().attachments.revision;
    setBusy(true);
    setError(null);
    try {
      const page = await runtime.list(scope, after);
      if (ticket !== generation.current || state.read().attachments.revision !== attachmentRevision) return;
      setPageRevision(attachmentRevision);
      setRows((current) => after === null ? page.attachments
        : [...new Map([...current, ...page.attachments].map((item) => [item.id, item])).values()]);
      setCursor(page.nextCursor);
      state.update((current) => {
        if (current.attachments.revision !== attachmentRevision) return current;
        const known = new Map(current.attachments.known);
        for (const item of page.attachments) known.set(item.id, item);
        while (known.size > 256) {
          const oldest = known.keys().next().value;
          if (oldest === undefined) break;
          known.delete(oldest);
        }
        return { ...current, attachments: { ...current.attachments, known } };
      });
    } catch (cause) {
      if (ticket !== generation.current) return;
      if (after === null) { setRows([]); setCursor(null); }
      setError(interactiveErrorCode(cause));
    } finally { if (ticket === generation.current) setBusy(false); }
  }
  useEffect(() => {
    void load(null);
    return () => { generation.current += 1; };
  }, [runtime, scope, draft.revision, refresh]);
  const preview = useCallback(() => selected === null ? Promise.reject(new Error("missing attachment"))
    : runtime.preview(scope, selected), [runtime, scope, selected, draft.revision, refresh]);
  const visual = useCallback((signal: AbortSignal) => selected === null || runtime.previewVisual === undefined
    ? Promise.reject(new Error("missing attachment")) : runtime.previewVisual(scope, selected, signal), [runtime, scope, selected]);

  return <div className="interactive-attachment-files">
    <header><strong>会话附件</strong><button type="button" className="interactive-session__control" title="刷新会话附件"
      aria-label="刷新会话附件" disabled={busy} onClick={() => setRefresh((value) => value + 1)}><RefreshCw size={15} aria-hidden="true" /></button></header>
    {error === null ? null : <p role="alert">无法读取会话附件（{error}）。</p>}
    {busy ? <p role="status">正在读取会话附件</p> : error === null && rows.length === 0 ? <p>暂无附件</p> : null}
    {rows.length === 0 ? null : <ul aria-label="已授权附件">
      {rows.map((item) => <li key={item.id}><ConversationFileTarget attachment={{ kind: "workbench", id: item.id }} name={item.name}>
        <button type="button" className="interactive-session__control"
        title={item.name} aria-pressed={selected === item.id} onClick={() =>
          state.update((current) => ({ ...current, attachments: { ...current.attachments, previewId: item.id } }))}>
        <File size={15} aria-hidden="true" /><span>{item.name}</span><small>{conversationFileSize(item.size)}</small>
      </button></ConversationFileTarget></li>)}
    </ul>}
    {cursor === null || pageRevision !== draft.revision ? null : <button type="button" className="interactive-session__control" disabled={busy} onClick={() => void load(cursor)}>更多附件</button>}
    {selected === null ? null : <ConversationBoundedPreview
      title={rows.find((item) => item.id === selected)?.name ?? draft.known.get(selected)?.name ?? "附件预览"} read={preview}
      {...(runtime.previewVisual === undefined ? {} : { readVisual: visual })}
      {...(requested?.id === selected && requested.onDisplay !== undefined ? { onDisplay: requested.onDisplay } : {})} />}
  </div>;
}
