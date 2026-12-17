import { ArrowDown, ArrowUp, Clock3, Paperclip, Pencil, Play, RefreshCw, SendHorizontal, Trash2 } from "lucide-react";
import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState, useSyncExternalStore, type RefObject } from "react";
import { conversationSessionMutationId } from "../../platform/conversation-session-runtime.js";
import { isOfficialCliModelRef, type InteractiveConversationRef, type InteractiveTurnRef } from "../../platform/interactive-conversation-runtime.js";
import { checkedQueueMutationReceipt, isQueuePromotion, type InteractiveQueue, type InteractiveQueueRuntime, type QueueEntry,
  type QueueMutation, type QueueMutationReceipt } from "../../platform/interactive-queue-runtime.js";
import { interactiveMessageTextError } from "./interactive-message-input.js";
import { interactiveErrorCode, interactiveMutationRefusalReason, type InteractivePendingQueue, type InteractiveSessionState } from "./interactive-session-state.js";

type Edit = Readonly<{ id: string; text: string; revision: number; hasAttachments: boolean }>;
type QueueCheck = Readonly<{ operation: InteractivePendingQueue; revision: number }>;
export type QueueSendTarget = Readonly<{ kind: "start" }> | Readonly<{ kind: "steer"; turn: InteractiveTurnRef; modelRef: string | null }> |
  Readonly<{ kind: "blocked"; reason: string }>;
const promotionNotice = {
  pending: "已接纳插话，等待纳入本轮。",
  included: "插话已记入本轮记录。",
  not_included: "本轮结束前未纳入插话。",
} as const;
type QueueAdmission = Readonly<{ revision: number; status: keyof typeof promotionNotice }>;
const promotionRefusalReasons = new Map<string, string>([
  ["llm.interactive.turn_stale", "目标轮次已结束或已切换"],
  ["llm.interactive.turn_compacting", "目标轮次正在压缩上下文"],
  ["llm.interactive.queue_steer_incompatible", "队列消息的模型或运行方式与本轮不兼容"],
  ["llm.interactive.queue_steer_has_attachments", "带附件的消息不能插入本轮"],
  ["llm.interactive.queue_steer_policy_changed", "队列消息的运行权限或设置已变化"],
  ["llm.interactive.queue_full", "本轮待纳入的插话已满"],
]);
// The transcript's queue projection caps text at 256 Unicode code points, without a truncation flag.
const queuePreviewLimit = 256;
const previewLeaveDelayMs = 180;
type ReadOriginal = (entryId: string, revision: number) => Promise<string | null>;

function QueueOriginal({ id, anchor, popup, dismiss, entry, revision, original, readOriginal, model }: Readonly<{
  id: string; anchor: RefObject<HTMLDivElement | null>; popup: RefObject<HTMLDivElement | null>;
  dismiss: () => void; entry: QueueEntry; revision: number; original: string | undefined; readOriginal: ReadOriginal; model: string;
}>) {
  const [loaded, setLoaded] = useState<string | null>();
  useEffect(() => {
    if (original !== undefined) return;
    let current = true;
    void readOriginal(entry.entry_id, revision).then(
      (text) => { if (current) setLoaded(text); },
      () => { if (current) setLoaded(null); },
    );
    return () => { current = false; };
  }, [entry.entry_id, original, readOriginal, revision]);

  useLayoutEffect(() => {
    const target = anchor.current;
    const element = popup.current;
    const view = target?.ownerDocument.defaultView;
    if (!target || !element || !view) return;
    const queue = target.closest(".interactive-queue") ?? target;
    const place = () => {
      const rect = target.getBoundingClientRect();
      const list = target.closest(".interactive-queue__list")?.getBoundingClientRect();
      if (list && (rect.bottom <= list.top || rect.top >= list.bottom)) {
        dismiss();
        return;
      }
      const inset = 8;
      const bounds = queue.getBoundingClientRect();
      const top = Math.min(rect.top, bounds.top);
      const bottom = Math.max(rect.bottom, bounds.bottom);
      const above = top - inset;
      const below = view.innerHeight - bottom - inset;
      const before = above >= 120 || above >= below;
      // The message column ends before every row's action buttons, even on narrow screens.
      const left = Math.max(inset, rect.left);
      const width = Math.min(440, rect.right - left, view.innerWidth - inset - left);
      if (width <= 0 || Math.max(above, below) <= 0) {
        dismiss();
        return;
      }
      element.style.width = width + "px";
      element.style.left = left + "px";
      element.style.maxHeight = Math.max(0, Math.min(240, before ? above : below)) + "px";
      element.style.top = before ? "auto" : bottom + "px";
      element.style.bottom = before ? view.innerHeight - top + "px" : "auto";
    };
    const escape = (event: KeyboardEvent) => { if (event.key === "Escape") dismiss(); };
    const outside = (event: PointerEvent) => { if (!event.composedPath().includes(target)) dismiss(); };
    place();
    element.showPopover?.();
    const resize = typeof view.ResizeObserver === "function" ? new view.ResizeObserver(place) : null;
    resize?.observe(target);
    resize?.observe(queue);
    target.ownerDocument.addEventListener("pointerdown", outside, true);
    view.addEventListener("resize", place);
    view.addEventListener("scroll", place, true);
    view.addEventListener("keydown", escape);
    view.addEventListener("blur", dismiss);
    return () => {
      if (typeof element.hidePopover === "function" && element.matches(":popover-open")) element.hidePopover();
      resize?.disconnect();
      target.ownerDocument.removeEventListener("pointerdown", outside, true);
      view.removeEventListener("resize", place);
      view.removeEventListener("scroll", place, true);
      view.removeEventListener("keydown", escape);
      view.removeEventListener("blur", dismiss);
    };
  }, [anchor, dismiss, popup]);

  const text = original ?? loaded;
  return <div className="interactive-queue__preview" id={id} ref={popup} popover="manual" role="tooltip">
    {text == null
      ? <div role="status">{text === undefined ? "正在读取队列原文…" : "暂未取得队列原文。"}</div>
      : <div className="interactive-queue__original">{text || "附件消息"}</div>}
    <div className="interactive-queue__meta">{model}{entry.attachment_ids.length === 0 ? "" : " · " + entry.attachment_ids.length + " 个附件"}</div>
  </div>;
}

function QueueExcerpt({ entry, revision, complete, active, onOpen, onClose, readOriginal, model }: Readonly<{
  entry: QueueEntry; revision: number; complete: boolean; active: boolean;
  onOpen: (id: string) => void; onClose: (id: string) => void; readOriginal: ReadOriginal; model: string;
}>) {
  const previewId = useId();
  const anchor = useRef<HTMLDivElement>(null);
  const popup = useRef<HTMLDivElement>(null);
  const leaveTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const cancelLeave = useCallback(() => {
    if (leaveTimer.current !== null) clearTimeout(leaveTimer.current);
    leaveTimer.current = null;
  }, []);
  useEffect(() => cancelLeave, [active, cancelLeave]);
  const dismiss = useCallback(() => { cancelLeave(); onClose(entry.entry_id); }, [cancelLeave, entry.entry_id, onClose]);
  return <div className="interactive-queue__message" ref={anchor}
    onPointerEnter={(event) => { cancelLeave(); if (event.pointerType !== "touch") onOpen(entry.entry_id); }}
    onPointerLeave={(event) => {
      if (!active || event.currentTarget.contains(event.currentTarget.ownerDocument.activeElement)) return;
      if (event.relatedTarget === null) { dismiss(); return; }
      cancelLeave();
      leaveTimer.current = setTimeout(dismiss, previewLeaveDelayMs);
    }}
    onBlur={(event) => {
      if (!event.currentTarget.contains(event.relatedTarget) && !event.currentTarget.matches(":hover")) dismiss();
    }}>
    <button type="button" className="interactive-queue__excerpt" aria-expanded={active} aria-describedby={active ? previewId : undefined}
      onClick={() => onOpen(entry.entry_id)} onFocus={() => onOpen(entry.entry_id)} onKeyDown={(event) => {
        const panel = popup.current;
        if (!panel || panel.scrollHeight <= panel.clientHeight) return;
        const steps: Record<string, number> = { ArrowDown: 20, ArrowUp: -20, PageDown: panel.clientHeight, PageUp: -panel.clientHeight,
          Home: -panel.scrollHeight, End: panel.scrollHeight };
        if (!Object.hasOwn(steps, event.key)) return;
        event.preventDefault();
        panel.scrollTop += steps[event.key] ?? 0;
      }}>{entry.text.replace(/\s+/gu, " ").trim() || "附件消息"}</button>
    {entry.attachment_ids.length === 0 ? null : <span className="interactive-queue__files" title={entry.attachment_ids.length + " 个附件"}>
      <Paperclip size={12} aria-hidden="true" />{entry.attachment_ids.length}</span>}
    {active ? <QueueOriginal key={revision} id={previewId} anchor={anchor} popup={popup} dismiss={dismiss} entry={entry} revision={revision}
      original={complete || [...entry.text].length < queuePreviewLimit ? entry.text : undefined} readOriginal={readOriginal} model={model} /> : null}
  </div>;
}

export function InteractiveQueuePanel({ runtime, scope, state, projection, canManage, canReadReceipt, sendTarget, modelNames, onChanged,
  holdStartTemplate }: Readonly<{
  runtime: InteractiveQueueRuntime; scope: InteractiveConversationRef; projection?: InteractiveQueue;
  state: InteractiveSessionState; canManage: boolean; canReadReceipt: boolean; sendTarget: QueueSendTarget; modelNames?: ReadonlyMap<string, string>;
  holdStartTemplate?: (() => (() => void) | null) | undefined;
  onChanged: () => void;
}>) {
  const stored = useSyncExternalStore(state.subscribe, state.read, state.read);
  const editHintId = useId();
  const editErrorId = `${editHintId}-text-error`;
  const pending = stored.queueMutation;
  const [full, setFull] = useState<InteractiveQueue | null>(null);
  const [edit, setEdit] = useState<Edit | null>(null);
  const [checked, setChecked] = useState<QueueCheck | null>(null);
  const [readBusy, setReadBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [admission, setAdmission] = useState<QueueAdmission | null>(null);
  const [previewEntry, setPreviewEntry] = useState<string | null>(null);
  const live = useRef(false);
  const reading = useRef(false);
  const readFlight = useRef<Promise<InteractiveQueue> | null>(null);
  const recentQueue = useRef<InteractiveQueue | null>(null);
  const projectedRevision = useRef(projection?.revision ?? 0);
  const editor = useRef<HTMLTextAreaElement>(null);
  useEffect(() => { live.current = true; return () => { live.current = false; }; }, []);
  useLayoutEffect(() => { editor.current?.focus(); }, [edit?.id, edit?.revision]);
  useLayoutEffect(() => { projectedRevision.current = projection?.revision ?? 0; }, [projection?.revision]);
  const snapshot = projection !== undefined && full !== null && full.revision >= projection.revision ? full : projection;
  const closePreview = useCallback((id: string) => setPreviewEntry((current) => current === id ? null : current), []);

  const readQueue = useCallback(async () => {
    const result = await runtime.read(scope);
    if (live.current && (recentQueue.current === null || result.revision >= recentQueue.current.revision)) recentQueue.current = result;
    return result;
  }, [runtime, scope]);
  const readLatest = useCallback(() => readFlight.current ??= readQueue()
    .finally(() => { readFlight.current = null; }), [readQueue]);

  const readOriginal = useCallback<ReadOriginal>(async (entryId, revision) => {
    const result = recentQueue.current?.revision === revision ? recentQueue.current : await readLatest();
    if (result.revision !== revision) {
      if (live.current && result.revision > revision) onChanged();
      return null;
    }
    return result.entries.find((entry) => entry.entry_id === entryId)?.text ?? null;
  }, [onChanged, readLatest]);

  function revisionFloor(minimum = 0) {
    return Math.max(minimum, state.read().queueReceiptRevision, projectedRevision.current, recentQueue.current?.revision ?? 0);
  }

  function acceptSnapshot(result: InteractiveQueue, minimum = 0): boolean {
    if (result.revision < revisionFloor(minimum)) {
      setError("读取到较早的队列状态，请重试。");
      return false;
    }
    setFull(result);
    return true;
  }

  async function refreshQueue() {
    if (reading.current || state.read().queueMutation !== null) return;
    reading.current = true;
    setReadBusy(true);
    setError(null);
    try {
      const result = await readQueue();
      if (live.current && acceptSnapshot(result)) onChanged();
    } catch {
      if (live.current) setError("队列状态读取失败。");
    } finally {
      reading.current = false;
      if (live.current) setReadBusy(false);
    }
  }

  async function openEdit(entryId: string): Promise<void> {
    if (reading.current) return;
    reading.current = true;
    setReadBusy(true);
    setError(null);
    setPreviewEntry(null);
    try {
      const result = await readLatest();
      if (!live.current) return;
      setFull((current) => current === null || result.revision >= current.revision ? result : current);
      const entry = result.entries.find((item) => item.entry_id === entryId);
      if (entry === undefined) setError("此项已不在队列中。");
      else setEdit({ id: entry.entry_id, text: entry.text, revision: result.revision, hasAttachments: entry.attachment_ids.length > 0 });
    } catch {
      if (live.current) setError("队列读取失败。");
    } finally {
      reading.current = false;
      if (live.current) setReadBusy(false);
    }
  }

  function finish(operation: InteractivePendingQueue, receipt: QueueMutationReceipt) {
    if (state.read().queueMutation !== operation) return;
    state.update((current) => ({
      ...current, queueMutation: null, queueReceiptRevision: Math.max(current.queueReceiptRevision, receipt.revision),
    }));
    if (!live.current) return;
    setChecked(null);
    setEdit(null);
    setError(null);
    setAdmission(receipt.disposition === "queued" ? { revision: receipt.revision, status: receipt.promotion?.status ?? "pending" } : null);
  }

  async function apply(operation: QueueMutation) {
    const current = state.read();
    if (!canManage || reading.current || operation.request.expected_revision < revisionFloor() || current.queueMutation !== null ||
        current.pending !== null || current.compaction !== null || current.stop !== null) return;
    const release = operation.action === "start" && !isQueuePromotion(operation) ? holdStartTemplate?.() : undefined;
    if (release === null) return;
    const submitted = { operation, state: "submitting" } as const;
    try {
      state.update((current) => ({ ...current, queueMutation: submitted }));
      setError(null);
      setAdmission(null);
      finish(submitted, checkedQueueMutationReceipt(operation, await runtime.mutate(operation)));
    } catch (cause) {
      const code = interactiveErrorCode(cause);
      const promotion = isQueuePromotion(operation);
      const stale = code === "llm.interactive.queue_conflict" || code === "llm.interactive.queue_entry_missing";
      const refusal = (promotion ? promotionRefusalReasons.get(code) : undefined) ?? interactiveMutationRefusalReason(cause);
      const uncertain = !stale && refusal === null;
      state.update((current) => current.queueMutation !== submitted ? current :
        { ...current, queueMutation: uncertain ? { operation, state: "unknown" } : null });
      if (live.current && !uncertain) {
        if (stale || (promotion && (code === "llm.interactive.turn_stale" || code === "llm.interactive.turn_compacting"))) onChanged();
        setError(promotion ? `未插话：${refusal ?? "队列已变化"}。本次操作未改动队列。`
          : stale ? "队列已变化，未提交修改。"
          : code === "llm.interactive.queue_entry_interrupted" ? "此项原有的执行设置已失效，未发送。可打开原文，另行确认后发送。"
          : "队列操作未接纳：" + refusal + "。");
      }
    } finally { release?.(); }
  }

  async function reconcile(operation: InteractivePendingQueue) {
    if (!canReadReceipt || reading.current || operation.state !== "unknown" || state.read().queueMutation !== operation) return;
    reading.current = true;
    setReadBusy(true);
    setError(null);
    setChecked(null);
    let receiptMissing = false;
    try {
      const intent = operation.operation;
      const value = await runtime.readReceipt(scope, intent.request.request_id);
      if (value !== null) {
        finish(operation, checkedQueueMutationReceipt(intent, value));
        return;
      }
      if (!live.current || state.read().queueMutation !== operation) return;
      if (isQueuePromotion(intent)) {
        setError("暂未找到原队列操作的回执，插话结果未确认。未重新提交。");
        return;
      }
      receiptMissing = true;
      const result = await readQueue();
      if (!live.current || state.read().queueMutation !== operation || !acceptSnapshot(result, intent.request.expected_revision)) return;
      if (intent.action === "update") {
        const { entry_id, text, expected_revision } = intent.request;
        const entry = result.entries.find((item) => item.entry_id === entry_id);
        setEdit((current) => current ?? { id: entry_id, text, revision: expected_revision, hasAttachments: Boolean(entry?.attachment_ids.length) });
      }
      setChecked({ operation, revision: result.revision });
    } catch {
      if (live.current && state.read().queueMutation === operation) setError(receiptMissing ? "队列状态读取失败，尚不能解除等待。" : "原回执读取失败。");
    } finally {
      reading.current = false;
      if (live.current) setReadBusy(false);
    }
  }

  function release(check: QueueCheck) {
    if (!canReadReceipt || reading.current || state.read().queueMutation !== check.operation) return;
    if (check.revision < revisionFloor()) {
      setChecked(null);
      setError("队列状态已变化，请重新核对。");
      return;
    }
    // The observed revision fences older transcript data, not the unknown operation's outcome.
    state.update((current) => ({ ...current, queueMutation: null, queueReceiptRevision: check.revision }));
    setChecked(null);
    setError(null);
  }

  const emptyPaused = snapshot?.paused === true && snapshot.entries.length === 0;
  const admitting = admission !== null && (projection?.revision ?? 0) < admission.revision ? admission : null;
  if (!emptyPaused && snapshot?.entries.length === 0 && pending === null && error === null && edit === null && admitting === null) return null;
  if (snapshot === undefined && pending === null && error === null && admitting === null) return null;
  const stale = (snapshot?.revision ?? 0) < stored.queueReceiptRevision;
  const locked = !canManage || readBusy || pending !== null || stale;
  const checkedPending = checked !== null && checked.operation === pending &&
    checked.revision >= Math.max(stored.queueReceiptRevision, snapshot?.revision ?? 0) ? checked : null;
  const sendBlock = sendTarget.kind === "blocked" ? sendTarget.reason : locked ? "队列状态尚未确认" : null;
  const blockedForEntry = (entry: QueueEntry) => {
    if (sendBlock !== null || sendTarget.kind !== "steer") return sendBlock;
    if (entry.attachment_ids.length > 0) return "带附件的消息不能插入本轮";
    if (isOfficialCliModelRef(entry.model_option_ref)) return "官方 CLI 任务只能作为新一轮发送";
    if (entry.model_option_ref !== null && sendTarget.modelRef !== null && entry.model_option_ref !== sendTarget.modelRef)
      return "队列消息与本轮使用的模型不同，不能插话";
    return null;
  };
  const entries = snapshot?.entries ?? [];
  const editTextError = edit === null ? null : interactiveMessageTextError(edit.text);
  const validEdit = edit !== null && editTextError === null && (edit.text === "" ? edit.hasAttachments : Boolean(edit.text.trim()));
  const base = (expected_revision: number) => ({ ...scope, request_id: conversationSessionMutationId(), expected_revision });
  const sendNow = (entry: QueueEntry, revision: number) => {
    if (blockedForEntry(entry) !== null || sendTarget.kind === "blocked") return;
    const request = { ...base(revision), entry_id: entry.entry_id };
    void apply({ action: "start", request: sendTarget.kind === "steer"
      ? { ...request, expected_turn_id: sendTarget.turn.turn_id, expected_turn_epoch: sendTarget.turn.turn_epoch }
      : request });
  };
  const shift = (index: number, offset: number, revision: number) => {
    const ids = entries.map((item) => item.entry_id);
    const source = ids[index];
    const destination = ids[index + offset];
    if (source === undefined || destination === undefined) return;
    ids[index] = destination;
    ids[index + offset] = source;
    void apply({ action: "reorder", request: { ...base(revision), entry_ids: ids } });
  };
  return <section className="interactive-queue" aria-label="队列操作">
    <header className="interactive-queue__heading">
      <span><Clock3 size={13} aria-hidden="true" />待发送 {snapshot === undefined ? "待核对" : entries.length}{snapshot?.paused ? " · 已暂停" : ""}</span>
      {snapshot?.paused && entries.length > 0 ? <button type="button" className="interactive-session__control" disabled={locked || sendTarget.kind !== "start"}
        onClick={() => void apply({ action: "start", request: base(snapshot.revision) })}><Play size={13} aria-hidden="true" />继续队列</button> : null}
      {emptyPaused ? <button type="button" className="interactive-session__control" disabled={readBusy || pending !== null}
        onClick={() => void refreshQueue()}><RefreshCw size={13} aria-hidden="true" />刷新队列状态</button> : null}
    </header>
      {emptyPaused ? <p role="status">队列暂停不影响发送新消息或将新消息加入队列。</p> : null}
      {error === null ? null : <p role="alert">{error}</p>}
      {admitting !== null ? <p role="status">{promotionNotice[admitting.status]}</p>
        : stale && pending === null ? <p role="status">正在更新队列</p> : null}
      {pending?.state === "unknown" ? <div className="interactive-queue__status" role="status">
        <span>{checkedPending !== null ? "已读取队列状态，但未找到原回执。不会重新提交原操作。"
          : isQueuePromotion(pending.operation) ? "插话的原队列回执未确认" : "队列操作结果未确认"}</span>
        <button type="button" className="interactive-session__control" disabled={readBusy || !canReadReceipt} onClick={() => void reconcile(pending)}>
          <RefreshCw size={14} aria-hidden="true" />核对原队列操作</button>
        {checkedPending === null ? null : <button type="button" className="interactive-session__control" disabled={readBusy || !canReadReceipt}
          onClick={() => release(checkedPending)}>已核对，解除等待</button>}
      </div> : null}
      {pending?.state === "submitting" ? <p role="status">正在提交队列操作</p> : null}
      {snapshot !== undefined && edit !== null && !entries.some((entry) => entry.entry_id === edit.id) ? <div className="interactive-queue__edit">
        <p role="status">此项已不在队列中，编辑草稿仍保留。</p>
        <textarea aria-label="队列编辑草稿" readOnly value={edit.text} />
        <button className="interactive-session__control" type="button" onClick={() => setEdit(null)}>关闭</button>
      </div> : null}
      {snapshot === undefined || entries.length === 0 ? null : <ol className="interactive-queue__list" aria-label="待发送消息">{entries.map((entry, index) => <li key={entry.entry_id}>
        <div className="interactive-queue__row">
          <QueueExcerpt entry={entry} revision={snapshot.revision} complete={snapshot === full} active={!stale && previewEntry === entry.entry_id}
            onOpen={setPreviewEntry} onClose={closePreview} readOriginal={readOriginal}
            model={entry.model_option_ref === null ? "默认模型" : modelNames?.get(entry.model_option_ref) ?? "所选模型"} />
          <div className="interactive-queue__actions">
            <button type="button" className="interactive-session__control" title="上移" aria-label="上移待发送消息" disabled={locked || index === 0}
              onClick={() => shift(index, -1, snapshot.revision)}><ArrowUp size={13} aria-hidden="true" /></button>
            <button type="button" className="interactive-session__control" title="下移" aria-label="下移待发送消息" disabled={locked || index === entries.length - 1}
              onClick={() => shift(index, 1, snapshot.revision)}><ArrowDown size={13} aria-hidden="true" /></button>
            <button type="button" className="interactive-session__control" title="编辑" aria-label="编辑待发送消息" disabled={locked || edit?.id === entry.entry_id && edit.revision === snapshot.revision}
              onClick={() => void openEdit(entry.entry_id)}><Pencil size={13} aria-hidden="true" /></button>
            <button type="button" className="interactive-session__control" aria-label="发送此项" disabled={blockedForEntry(entry) !== null}
              aria-description={blockedForEntry(entry) ?? undefined}
              title={blockedForEntry(entry) ?? (sendTarget.kind === "steer" ? "立即发送，插话到本轮" : "立即发送")}
              onClick={() => sendNow(entry, snapshot.revision)}><SendHorizontal size={13} aria-hidden="true" /></button>
            <button type="button" className="interactive-session__control" title="删除" aria-label="删除待发送消息" data-tone="danger" disabled={locked}
              onClick={() => void apply({ action: "remove", request: { ...base(snapshot.revision), entry_id: entry.entry_id } })}><Trash2 size={13} aria-hidden="true" /></button>
          </div>
        </div>
        {edit?.id === entry.entry_id ? <form className="interactive-queue__edit" onSubmit={(event) => {
          event.preventDefault();
          if (edit.revision === snapshot.revision && validEdit) void apply({ action: "update", request: { ...base(edit.revision), entry_id: entry.entry_id, text: edit.text } });
        }}>
          <textarea ref={editor} aria-label="待发送消息正文" aria-describedby={editTextError === null ? editHintId : `${editHintId} ${editErrorId}`}
            aria-invalid={editTextError !== null || undefined} value={edit.text} disabled={locked} onChange={(event) => setEdit({ ...edit, text: event.currentTarget.value })} />
          {editTextError === null ? null : <p id={editErrorId} role="alert">{editTextError}</p>}
          <p id={editHintId}>保存后将按当前模型、工具与插件设置重新准备发送。</p>
          <div className="interactive-session__actions">
            <button className="interactive-session__control" type="submit" disabled={locked || !validEdit || edit.revision !== snapshot.revision}>保存</button>
            <button className="interactive-session__control" type="button" disabled={pending !== null} onClick={() => setEdit(null)}>取消</button>
          </div>
          {edit.revision !== snapshot.revision ? <p role="status">队列版本已变化，编辑草稿仍保留。</p> : null}
        </form> : null}
      </li>)}</ol>}
  </section>;
}
