import { ArrowLeft, CalendarClock, Pause, Pencil, Play, Plus, RefreshCw, Trash2, X } from "lucide-react";
import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import { conversationSessionMutationId } from "../../platform/conversation-session-runtime.js";
import { looksLikeWorkbenchConversationLink, parseWorkbenchConversationLink, workbenchConversationId,
  WORKBENCH_LINK_LIMIT } from "../../platform/workbench-conversation-link.js";
import type { InteractiveConversationRuntime, InteractiveProject, InteractiveSession } from "../../platform/interactive-conversation-runtime.js";
import type {
  InteractiveScheduleRuntime, ScheduleCreateRequest, ScheduleDefinitionInput, ScheduleRecord, ScheduleRemoveRequest,
  ScheduleSetEnabledRequest, ScheduleTiming, ScheduleUpdateRequest,
} from "../../platform/interactive-schedule-runtime.js";
import { DesktopRuntimeError } from "../../platform/ipc-client.js";
import { LocalConfirmationLayer } from "../../ui/confirmation-layer.js";
import { interactiveErrorCode, interactiveMutationUnconfirmed } from "./interactive-session-state.js";
import stylesheet from "./interactive-schedules.css?inline";

export function InteractiveSchedulesStyles() { return <style>{stylesheet}</style>; }

type RemoveOperation = Readonly<{ kind: "remove"; request: ScheduleRemoveRequest }>;
type Operation =
  | Readonly<{ kind: "create"; request: ScheduleCreateRequest }>
  | Readonly<{ kind: "update"; request: ScheduleUpdateRequest }>
  | Readonly<{ kind: "setEnabled"; request: ScheduleSetEnabledRequest }>
  | RemoveOperation;
type Removal = Readonly<{ kind: "single"; row: ScheduleRecord }> | Readonly<{ kind: "completed"; rows: readonly ScheduleRecord[] }>;
type Editor = Readonly<{ key: number; record: ScheduleRecord | null }>;
type Journal = {
  runtime: InteractiveScheduleRuntime; conversationRuntime: InteractiveConversationRuntime; workspaceId: string;
  operation: Operation | null; inFlight: boolean; uncertain: boolean; error: string | null; reloadVersion: number;
};
type Scope = {
  active: boolean; workspaceId: string | null; runtime: InteractiveScheduleRuntime | undefined; journal: Journal | null;
  open: boolean; loaded: boolean; rows: readonly ScheduleRecord[];
  read: number; reading: boolean; detail: number; getting: boolean;
  editor: Editor | null; removal: Removal | null; editorSequence: number;
  seenReload: number; attemptedReload: number;
};
type Screen = {
  scope: Scope; open: boolean; rows: readonly ScheduleRecord[]; loading: boolean; loaded: boolean;
  error: string | null; storageBlocked: boolean; editorError: string | null; editor: Editor | null; editingId: string | null; removal: Removal | null;
};
const emptyScreen = (scope: Scope): Screen => ({
  scope, open: false, rows: [], loading: false, loaded: false, error: null, storageBlocked: false,
  editorError: null, editor: null, editingId: null, removal: null,
});
function mutationUnconfirmed(cause: unknown) {
  const code = interactiveErrorCode(cause);
  if (code === "conversation.framework.schedule_request_invalid") return false;
  return code === "conversation.framework.schedule_response_unconfirmed" || interactiveMutationUnconfirmed(cause)
    || !(cause instanceof DesktopRuntimeError);
}

function isCompletedSchedule(row: ScheduleRecord) {
  // An old or recurring occurrence can be complete while its schedule remains usable.
  return row.definition.enabled && row.definition.timing.kind === "once" && row.state === "no_next_run"
    && row.next_due_unix_ms === null && row.latest_occurrence?.outcome === "completed"
    && row.latest_occurrence.schedule_revision === row.revision
    && row.latest_occurrence.due_unix_ms === row.definition.timing.at_unix_ms;
}

export function useInteractiveSchedules(runtime: InteractiveScheduleRuntime | undefined, active: boolean, workspaceId: string | null,
  conversationRuntime: InteractiveConversationRuntime) {
  // Keep unresolved requests across navigation/deactivation, but never share them with another runtime/owner.
  const journals = useRef<Journal[]>([]);
  const journal = useMemo(() => {
    if (runtime === undefined || workspaceId === null) return null;
    const previous = journals.current.find((entry) => entry.runtime === runtime && entry.conversationRuntime === conversationRuntime && entry.workspaceId === workspaceId);
    if (previous) return previous;
    const entry: Journal = { runtime, conversationRuntime, workspaceId, operation: null, inFlight: false, uncertain: false, error: null, reloadVersion: 0 };
    journals.current.push(entry);
    return entry;
  }, [runtime, conversationRuntime, workspaceId]);
  const scope = useMemo<Scope>(() => ({
    active, workspaceId, runtime, journal, open: false, loaded: false, rows: [], read: 0, reading: false, detail: 0, getting: false,
    editor: null, removal: null, editorSequence: 0, seenReload: journal?.reloadVersion ?? 0, attemptedReload: journal?.reloadVersion ?? 0,
  }), [active, workspaceId, runtime, conversationRuntime, journal]);
  const current = useRef(scope);
  current.current = scope;
  const live = useRef(true);
  const [screen, setScreen] = useState(() => emptyScreen(scope));
  const [, setJournalVersion] = useState(0);
  const view = screen.scope === scope ? screen : emptyScreen(scope);
  const available = active && workspaceId !== null && runtime !== undefined;
  const busy = journal?.inFlight ?? false;
  const reloadVersion = journal?.reloadVersion ?? 0;
  const unknown = journal?.uncertain ? journal.operation : null;

  useEffect(() => { live.current = true; return () => { live.current = false; }; }, []);
  useEffect(() => () => { scope.read += 1; scope.detail += 1; }, [scope]);
  const isCurrent = useCallback(() => live.current && current.current === scope && scope.active
    && scope.workspaceId !== null && scope.runtime !== undefined, [scope]);
  const change = useCallback((update: (value: Screen) => Screen) => {
    if (!isCurrent()) return;
    setScreen((previous) => !isCurrent() ? previous : update(previous.scope === scope ? previous : emptyScreen(scope)));
  }, [isCurrent, scope]);
  const notify = useCallback((entry: Journal) => {
    if (live.current && current.current.active && current.current.journal === entry) setJournalVersion((value) => value + 1);
  }, []);

  const refresh = useCallback(async () => {
    if (!isCurrent() || scope.runtime === undefined) return;
    const generation = ++scope.read;
    const version = scope.journal?.reloadVersion ?? 0;
    scope.reading = true;
    scope.attemptedReload = version;
    change((value) => ({ ...value, loading: true, error: null }));
    try {
      const directory = scope.runtime.directory === undefined
        ? { schedules: await scope.runtime.list(), warning: null }
        : await scope.runtime.directory();
      const rows = directory.schedules;
      if (!isCurrent() || generation !== scope.read) return;
      if (rows.some((row) => row.owner.workspace_id !== scope.workspaceId)) {
        scope.rows = []; scope.loaded = false;
        change((value) => ({ ...value, rows: [], loaded: false, storageBlocked: false, error: "定时任务工作区不匹配。" }));
        return;
      }
      scope.rows = rows; scope.loaded = true; scope.seenReload = version;
      change((value) => ({ ...value, rows, loaded: true, storageBlocked: directory.warning !== null, error: null }));
    } catch (cause) {
      if (!isCurrent() || generation !== scope.read) return;
      scope.rows = []; scope.loaded = false;
      change((value) => ({ ...value, rows: [], loaded: false, storageBlocked: false, error: `无法读取定时任务（${interactiveErrorCode(cause)}）。` }));
    } finally {
      if (isCurrent() && generation === scope.read) {
        scope.reading = false;
        change((value) => ({ ...value, loading: false }));
      }
    }
  }, [scope, isCurrent, change]);

  // Reload once per confirmed mutation/rejection. A failed read needs a manual refresh, not an automatic retry loop.
  useEffect(() => {
    if (isCurrent() && !busy && !scope.reading && scope.attemptedReload !== reloadVersion) void refresh();
  }, [scope, isCurrent, refresh, busy, reloadVersion, view.loading]);

  function writable() {
    return isCurrent() && scope.open && scope.loaded && !scope.reading && !scope.getting && journal !== null
      && !journal.inFlight && journal.operation === null && scope.seenReload === journal.reloadVersion;
  }
  function show() {
    if (!isCurrent()) return false;
    if (scope.open) return true;
    scope.open = true;
    change((value) => ({ ...value, open: true }));
    void refresh();
    return true;
  }
  function close() {
    if (!isCurrent()) return;
    scope.open = false; scope.detail += 1; scope.getting = false; scope.removal = null;
    change((value) => ({ ...value, open: false, editingId: null, removal: null }));
  }
  function createDraft() {
    if (!writable() || scope.editor !== null || scope.removal !== null) return;
    const editor: Editor = { key: ++scope.editorSequence, record: null };
    scope.editor = editor;
    change((value) => ({ ...value, editor, editorError: null }));
  }
  async function edit(row: ScheduleRecord) {
    if (!writable() || scope.editor !== null || scope.removal !== null || !scope.rows.includes(row) || scope.runtime === undefined) return;
    const generation = ++scope.detail;
    scope.getting = true;
    change((value) => ({ ...value, editingId: row.schedule_id, editorError: null }));
    try {
      const record = await scope.runtime.get(row.schedule_id);
      if (!isCurrent() || !scope.open || generation !== scope.detail) return;
      if (record.owner.workspace_id !== scope.workspaceId || record.schedule_id !== row.schedule_id) {
        change((value) => ({ ...value, editorError: "定时任务引用不匹配。" }));
        return;
      }
      const editor: Editor = { key: ++scope.editorSequence, record };
      scope.editor = editor;
      change((value) => ({ ...value, editor }));
    } catch (cause) {
      if (isCurrent() && generation === scope.detail) change((value) => ({ ...value, editorError: `无法读取任务（${interactiveErrorCode(cause)}）。` }));
    } finally {
      if (isCurrent() && generation === scope.detail) {
        scope.getting = false;
        change((value) => ({ ...value, editingId: null }));
      }
    }
  }
  function cancelEditor() {
    if (!isCurrent() || journal?.inFlight) return;
    ++scope.detail;
    scope.getting = false;
    scope.editor = null;
    change((value) => ({ ...value, editor: null, editorError: null, editingId: null }));
  }

  async function execute(operation: Operation, replay = false, remaining: readonly RemoveOperation[] = []) {
    const entry = scope.journal;
    if (!isCurrent() || !scope.open || entry === null || entry.inFlight) return;
    if (replay ? !entry.uncertain || entry.operation !== operation : !writable()) return;
    entry.operation = operation; entry.inFlight = true; entry.uncertain = replay; entry.error = null;
    notify(entry);
    let applied = 0;
    let currentOperation = operation;
    try {
      for (const next of [operation, ...remaining]) {
        if (!isCurrent() || !scope.open) {
          entry.error = `已删除 ${applied} 个任务，剩余任务未提交。`;
          break;
        }
        currentOperation = next;
        entry.operation = next;
        switch (next.kind) {
          case "create": await entry.runtime.create(next.request); break;
          case "update": await entry.runtime.update(next.request); break;
          case "setEnabled": await entry.runtime.setEnabled(next.request); break;
          case "remove": await entry.runtime.remove(next.request); break;
        }
        applied += 1;
      }
      entry.operation = null; entry.uncertain = false; entry.reloadVersion += 1;
      if (isCurrent()) {
        scope.editor = null; scope.removal = null;
        change((value) => ({ ...value, editor: null, removal: null }));
      }
    } catch (cause) {
      // Once uncertain, only a successful replay of this exact request can unlock new mutations.
      const uncertain = replay || mutationUnconfirmed(cause);
      entry.operation = uncertain ? currentOperation : null; entry.uncertain = uncertain;
      const error = uncertain ? "操作结果未确认。" : `任务操作未接纳（${interactiveErrorCode(cause)}）。`;
      const batch = remaining.length > 0 ? `已删除 ${applied} 个任务，批量删除已停止。` : "";
      entry.error = batch + error;
      if (!uncertain) entry.reloadVersion += 1;
      if (isCurrent()) {
        scope.removal = null;
        change((value) => ({ ...value, removal: null }));
      }
    } finally {
      // Bookkeeping belongs to the original owner. Never invoke a captured old-scope read/write callback here.
      entry.inFlight = false;
      notify(entry);
    }
  }
  function save(editor: Editor, definition: ScheduleDefinitionInput) {
    if (!writable() || scope.editor !== editor) return;
    const operation_id = conversationSessionMutationId();
    void execute(editor.record === null ? { kind: "create", request: { operation_id, definition } }
      : { kind: "update", request: { operation_id, schedule_id: editor.record.schedule_id, expected_revision: editor.record.revision, definition } });
  }
  function toggle(row: ScheduleRecord) {
    if (!writable() || scope.editor !== null || scope.removal !== null || !scope.rows.includes(row)) return;
    void execute({ kind: "setEnabled", request: { operation_id: conversationSessionMutationId(), schedule_id: row.schedule_id,
      expected_revision: row.revision, enabled: !row.definition.enabled } });
  }
  function askRemove(row: ScheduleRecord) {
    if (!writable() || scope.editor !== null || scope.removal !== null || !scope.rows.includes(row)) return;
    const removal: Removal = { kind: "single", row };
    scope.removal = removal;
    change((value) => ({ ...value, removal }));
  }
  function askRemoveCompleted() {
    if (!writable() || scope.editor !== null || scope.removal !== null) return;
    const rows = scope.rows.filter(isCompletedSchedule);
    if (rows.length === 0) return;
    const removal: Removal = { kind: "completed", rows };
    scope.removal = removal;
    change((value) => ({ ...value, removal }));
  }
  function cancelRemove() {
    if (!isCurrent() || journal?.inFlight) return;
    scope.removal = null;
    change((value) => ({ ...value, removal: null }));
  }
  function confirmRemove() {
    const removal = scope.removal;
    if (!writable() || removal === null) return;
    const rows = removal.kind === "single" ? [removal.row] : removal.rows;
    if (rows.some((row) => !scope.rows.includes(row))) return;
    const [first, ...remaining] = rows.map((row): RemoveOperation => ({ kind: "remove", request: {
      operation_id: conversationSessionMutationId(), schedule_id: row.schedule_id, expected_revision: row.revision,
    } }));
    if (first !== undefined) void execute(first, false, remaining);
  }
  function reconcile() {
    if (journal?.uncertain && journal.operation !== null) void execute(journal.operation, true);
  }
  return { workspaceId, resolveSessionLink: conversationRuntime.resolveSessionLink,
    available, isOpen: available && view.open, rows: view.rows, loading: view.loading, loaded: view.loaded,
    error: view.error, storageBlocked: view.storageBlocked,
    editorError: view.editorError, editor: view.editor, editingId: view.editingId, removal: view.removal,
    busy, unknown, operationError: journal?.error ?? null, canEdit: writable(),
    show, close, refresh, createDraft, edit, cancelEditor, save, toggle, askRemove, askRemoveCompleted, cancelRemove, confirmRemove, reconcile };
}
export type InteractiveScheduleController = ReturnType<typeof useInteractiveSchedules>;

type DirectoryRefs = Readonly<{ projects: readonly InteractiveProject[]; sessions: readonly InteractiveSession[] }>;
const utcLabel = (value: number) => new Date(value).toISOString().replace("T", " ").replace("Z", " UTC");
const timingLabels = { once: "单次", interval: "固定间隔", daily: "每天", weekly: "每周", monthly: "每月", yearly: "每年" } as const;
const weekdayLabels = ["周一", "周二", "周三", "周四", "周五", "周六", "周日"] as const;
type TimingKind = keyof typeof timingLabels;
function timingLabel(timing: ScheduleTiming) {
  if (timing.kind === "once") return `单次 · ${utcLabel(timing.at_unix_ms)}`;
  if (timing.kind === "interval") return `每 ${timing.interval_seconds} 秒 · ${utcLabel(timing.start_unix_ms)}`;
  const selector = timing.frequency === "weekly" ? ` ${timing.weekdays.map((day) => weekdayLabels[day]).join("、")}` : timing.frequency === "monthly" ? ` ${timing.day} 日`
    : timing.frequency === "yearly" ? ` ${timing.month} 月 ${timing.day} 日` : "";
  return `${timingLabels[timing.frequency]}${selector} · ${timing.local_time} · ${timing.timezone}`;
}

export function InteractiveSchedulesPage({ controller, directory }: Readonly<{ controller: InteractiveScheduleController; directory: DirectoryRefs }>) {
  if (!controller.available) return null;
  const editor = controller.editor;
  const editing = editor !== null || controller.editingId !== null;
  const rowBlocked = !controller.canEdit || editor !== null || controller.removal !== null;
  const removal = controller.removal;
  return <section className="interactive-schedules" aria-label="定时任务" hidden={!controller.isOpen}>
    <header className="interactive-schedules__heading">
      {editing ? <>
        <button type="button" className="interactive-schedules__button" aria-label="返回定时任务列表"
          disabled={controller.busy} onClick={controller.cancelEditor}><ArrowLeft size={16} aria-hidden="true" />返回</button>
        <h1>{editor?.record === null ? "新建定时任务" : "编辑定时任务"}</h1>
      </> : <><h1><CalendarClock size={18} aria-hidden="true" />定时任务</h1>
      <div className="interactive-schedules__actions">
        <button type="button" className="interactive-schedules__button" title="新建任务" disabled={rowBlocked} onClick={controller.createDraft}><Plus size={15} aria-hidden="true" />新建任务</button>
        <button type="button" className="interactive-schedules__button" disabled={rowBlocked || !controller.rows.some(isCompletedSchedule)}
          onClick={controller.askRemoveCompleted}><Trash2 size={15} aria-hidden="true" />删除已完成任务</button>
        <button type="button" className="interactive-schedules__button interactive-schedules__icon" title="刷新定时任务" aria-label="刷新定时任务"
          disabled={controller.loading || controller.busy || controller.editingId !== null || removal !== null} onClick={() => void controller.refresh()}><RefreshCw size={15} aria-hidden="true" /></button>
        <button type="button" className="interactive-schedules__button interactive-schedules__icon" title="返回会话" aria-label="返回会话" onClick={controller.close}><X size={15} aria-hidden="true" /></button>
      </div></>}
    </header>
    {controller.loading ? <p className="interactive-schedules__state" role="status">正在读取定时任务</p> : null}
    {controller.busy ? <p className="interactive-schedules__state" role="status">正在提交</p> : null}
    {controller.error !== null ? <p className="interactive-schedules__state" role="alert">{controller.error}</p> : null}
    {controller.storageBlocked ? <p className="interactive-schedules__state" role="alert">定时任务存储受限，暂不能执行新的定时运行。</p> : null}
    {controller.editorError !== null ? <p className="interactive-schedules__state" role="alert">{controller.editorError}</p> : null}
    {controller.operationError !== null || controller.unknown !== null ? <div className="interactive-schedules__notice" role="alert">
      <span>{controller.operationError ?? "正在核对原操作"}</span>
      {controller.unknown !== null ? <><code title="操作号">{controller.unknown.request.operation_id}</code>
        <button type="button" className="interactive-schedules__button" disabled={controller.busy} onClick={controller.reconcile}>核对原操作</button></> : null}
    </div> : null}
    {controller.editingId !== null ? <p className="interactive-schedules__state" role="status">正在读取任务</p> : null}
    {editor !== null ? <ScheduleEditor key={editor.key} record={editor.record} workspaceId={controller.workspaceId} directory={directory} disabled={!controller.canEdit}
      resolveSessionLink={controller.resolveSessionLink}
      busy={controller.busy} onCancel={controller.cancelEditor} onSave={(definition) => controller.save(editor, definition)} /> : null}
    {!editing && controller.rows.length > 0 ? <div className="interactive-schedules__table-scroll"><table className="interactive-schedules__table">
      <thead><tr><th scope="col">任务</th><th scope="col">时间</th><th scope="col">下次执行</th><th scope="col">状态</th><th scope="col">最近执行</th><th scope="col">操作</th></tr></thead>
      <tbody>{controller.rows.map((row) => <tr key={row.schedule_id}>
        <td className="interactive-schedules__title"><strong title={row.definition.title}>{row.definition.title}</strong></td>
        <td className="interactive-schedules__timing">{timingLabel(row.definition.timing)}</td>
        <td className="interactive-schedules__due">{row.next_due_unix_ms === null ? "—" : <time dateTime={new Date(row.next_due_unix_ms).toISOString()}>{utcLabel(row.next_due_unix_ms)}</time>}</td>
        <td className="interactive-schedules__enabled">{row.state === "waiting_for_occurrence" ? "等待上次结果"
          : !row.definition.enabled ? "已暂停" : row.next_due_unix_ms === null ? "无下次执行" : "已启用"}</td>
        <td>{row.latest_occurrence ? <span title={utcLabel(row.latest_occurrence.due_unix_ms)}>{({
          claimed: "已领取", accepted: "对话已接纳", unknown: "结果待核对", rejected: "未接纳",
          completed: "已完成", failed: "失败", cancelled: "已取消", missed: "已错过",
        } as const)[row.latest_occurrence.outcome]}</span> : "—"}</td>
        <td><div className="interactive-schedules__row-actions">
          <button type="button" className="interactive-schedules__button interactive-schedules__icon" title="编辑任务" aria-label={`编辑任务：${row.definition.title}`}
            disabled={rowBlocked} onClick={() => void controller.edit(row)}><Pencil size={15} aria-hidden="true" /></button>
          <button type="button" className="interactive-schedules__button interactive-schedules__icon" title={row.definition.enabled ? "暂停任务" : "启用任务"}
            aria-label={`${row.definition.enabled ? "暂停任务" : "启用任务"}：${row.definition.title}`} disabled={rowBlocked} onClick={() => controller.toggle(row)}>
            {row.definition.enabled ? <Pause size={15} aria-hidden="true" /> : <Play size={15} aria-hidden="true" />}
          </button>
          <button type="button" className="interactive-schedules__button interactive-schedules__icon" title="删除任务" aria-label={`删除任务：${row.definition.title}`}
            disabled={rowBlocked} onClick={() => controller.askRemove(row)}><Trash2 size={15} aria-hidden="true" /></button>
        </div></td>
      </tr>)}</tbody>
    </table></div> : null}
    {!editing && !controller.loading && controller.loaded && controller.error === null && controller.rows.length === 0 ? <p className="interactive-schedules__state">暂无定时任务</p> : null}
    {controller.isOpen && removal !== null ? <LocalConfirmationLayer model={{
      title: removal.kind === "single" ? "删除定时任务？" : "删除已完成任务？",
      summary: removal.kind === "single" ? removal.row.definition.title : `删除当前工作区内 ${removal.rows.length} 个已完成的一次性任务。已生成的会话不受影响。`,
      details: [], risk: "consequential", cancelLabel: "取消", confirmLabel: "删除" }} busy={controller.busy}
      error={controller.operationError} onCancel={controller.cancelRemove} onConfirm={controller.confirmRemove} /> : null}
  </section>;
}

type Clock = "utc" | "local";
type TimingDraft = {
  kind: TimingKind; clock: Clock; once: string; start: string; seconds: string; timezone: string; localTime: string;
  weekdays: readonly number[]; monthlyDay: string; month: string; yearlyDay: string;
};
type ScheduleDraft = {
  title: string; prompt: string; targetKind: "new_conversation" | "existing_conversation";
  projectId: string; projectTouched: boolean; conversationId: string; modelRef: string; modelTouched: boolean;
  missedPolicy: "" | "skip" | "latest"; enabled: "" | "true" | "false"; timing: TimingDraft;
};
const MAX_UNIX_MS = 253402300799999;
const refId = (value: string) => /^[0-9a-f]{32}$/u.test(value);
const pad = (value: number, width = 2) => String(value).padStart(width, "0");
function dateParts(date: Date, clock: Clock) {
  return clock === "utc" ? [date.getUTCFullYear(), date.getUTCMonth() + 1, date.getUTCDate(), date.getUTCHours(), date.getUTCMinutes(), date.getUTCSeconds(), date.getUTCMilliseconds()]
    : [date.getFullYear(), date.getMonth() + 1, date.getDate(), date.getHours(), date.getMinutes(), date.getSeconds(), date.getMilliseconds()];
}
function absoluteInput(value: number, clock: Clock) {
  const [year, month, day, hour, minute, second, millisecond] = dateParts(new Date(value), clock);
  return `${pad(year!, 4)}-${pad(month!)}-${pad(day!)}T${pad(hour!)}:${pad(minute!)}:${pad(second!)}.${pad(millisecond!, 3)}`;
}
function absoluteValue(value: string, clock: Clock): number | null {
  const match = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})(?::(\d{2})(?:\.(\d{1,3}))?)?$/u.exec(value);
  if (!match) return null;
  const parts = [Number(match[1]), Number(match[2]), Number(match[3]), Number(match[4]), Number(match[5]), Number(match[6] ?? 0), Number((match[7] ?? "0").padEnd(3, "0"))];
  const utc = new Date(0);
  utc.setUTCFullYear(parts[0]!, parts[1]! - 1, parts[2]!);
  utc.setUTCHours(parts[3]!, parts[4]!, parts[5]!, parts[6]!);
  const same = (date: Date, basis: Clock) => dateParts(date, basis).every((part, index) => part === parts[index]);
  const allowed = (instant: number) => Number.isSafeInteger(instant) && instant >= 0 && instant <= MAX_UNIX_MS;
  if (!same(utc, "utc")) return null;
  if (clock === "utc") return allowed(utc.getTime()) ? utc.getTime() : null;
  // Only absolute inputs use browser-local conversion. Calendar timing never enters this path.
  const local = new Date(0);
  local.setFullYear(parts[0]!, parts[1]! - 1, parts[2]!);
  local.setHours(parts[3]!, parts[4]!, parts[5]!, parts[6]!);
  if (!same(local, "local")) return null;
  const offsets = new Set([-172800000, -86400000, 0, 86400000, 172800000].map((delta) => new Date(local.getTime() + delta).getTimezoneOffset()));
  const candidates = [...offsets].map((offset) => utc.getTime() + offset * 60000)
    .filter((instant) => allowed(instant) && same(new Date(instant), "local"));
  // Reject ambiguous/nonexistent local absolute times instead of silently choosing an offset.
  return new Set(candidates).size === 1 ? candidates[0]! : null;
}
function timingDraft(timing?: ScheduleTiming): TimingDraft {
  const base: TimingDraft = { kind: "once", clock: "utc", once: "", start: "", seconds: "3600", timezone: "UTC", localTime: "09:00",
    weekdays: [], monthlyDay: "1", month: "1", yearlyDay: "1" };
  if (!timing) return base;
  if (timing.kind === "once") return { ...base, once: absoluteInput(timing.at_unix_ms, "utc") };
  if (timing.kind === "interval") return { ...base, kind: "interval", start: absoluteInput(timing.start_unix_ms, "utc"), seconds: String(timing.interval_seconds) };
  return { ...base, kind: timing.frequency, timezone: timing.timezone, localTime: timing.local_time,
    ...(timing.frequency === "weekly" ? { weekdays: [...timing.weekdays] } : {}),
    ...(timing.frequency === "monthly" ? { monthlyDay: String(timing.day) } : {}),
    ...(timing.frequency === "yearly" ? { month: String(timing.month), yearlyDay: String(timing.day) } : {}) };
}
function makeDraft(record: ScheduleRecord | null): ScheduleDraft {
  const definition = record?.definition;
  return { title: definition?.title ?? "", prompt: definition?.prompt ?? "", targetKind: definition?.target.kind ?? "new_conversation",
    projectId: definition?.target.project_id ?? "", projectTouched: definition !== undefined,
    conversationId: definition?.target.kind === "existing_conversation" ? definition.target.conversation_id : "",
    modelRef: definition?.model_option_ref ?? "", modelTouched: definition !== undefined,
    missedPolicy: definition?.missed_policy ?? "", enabled: definition === undefined ? "" : definition.enabled ? "true" : "false",
    timing: timingDraft(definition?.timing) };
}
function integer(value: string, minimum: number, maximum = Number.MAX_SAFE_INTEGER) {
  const result = Number(value);
  return /^\d+$/u.test(value) && Number.isSafeInteger(result) && result >= minimum && result <= maximum ? result : null;
}
function buildTiming(draft: TimingDraft): ScheduleTiming | string {
  if (draft.kind === "once" || draft.kind === "interval") {
    const instant = absoluteValue(draft.kind === "once" ? draft.once : draft.start, draft.clock);
    if (instant === null) return "时间无效或不唯一，请填写有效时间；本机时间可改用 UTC。";
    if (draft.kind === "once") return { kind: "once", at_unix_ms: instant };
    const seconds = integer(draft.seconds, 60);
    return seconds === null ? "间隔须为不少于 60 的整数秒。" : { kind: "interval", start_unix_ms: instant, interval_seconds: seconds };
  }
  if (draft.timezone.length === 0 || draft.timezone.includes("\0")) return "请填写时区引用。";
  if (!/^(?:[01][0-9]|2[0-3]):[0-5][0-9]$/u.test(draft.localTime)) return "请填写有效的本地时间。";
  const base = { kind: "calendar" as const, timezone: draft.timezone, local_time: draft.localTime };
  if (draft.kind === "daily") return { ...base, frequency: "daily" };
  if (draft.kind === "weekly") return draft.weekdays.length === 0 ? "请选择星期序号。" : { ...base, frequency: "weekly", weekdays: [...draft.weekdays] };
  const day = integer(draft.kind === "monthly" ? draft.monthlyDay : draft.yearlyDay, 1, 31);
  if (day === null) return "日期须为 1 至 31 的整数。";
  if (draft.kind === "monthly") return { ...base, frequency: "monthly", day };
  const month = integer(draft.month, 1, 12);
  if (month === null || day > ([31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][month - 1] ?? 0)) return "月份与日期不匹配。";
  return { ...base, frequency: "yearly", month, day };
}
function text(value: string, maximum: number, bytes = Number.MAX_SAFE_INTEGER) {
  if (/^[\u0009-\u000d\u001c-\u0020\u0085\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]*$/u.test(value)
    || value.includes("\0") || Array.from(value).length > maximum || new TextEncoder().encode(value).length > bytes) return false;
  for (let index = 0; index < value.length; index += 1) {
    const unit = value.charCodeAt(index);
    if (unit >= 0xd800 && unit <= 0xdbff) {
      const next = value.charCodeAt(++index);
      if (!(next >= 0xdc00 && next <= 0xdfff)) return false;
    } else if (unit >= 0xdc00 && unit <= 0xdfff) return false;
  }
  return true;
}
function definitionFromDraft(draft: ScheduleDraft): ScheduleDefinitionInput | string {
  if (!text(draft.title, 128)) return "请填写有效任务名称（最多 128 字）。";
  if (!text(draft.prompt, Number.MAX_SAFE_INTEGER, 24576)) return "请填写有效提示词（最多 24576 字节）。";
  if (draft.projectId !== "" && !refId(draft.projectId)) return "项目引用须为 32 位小写十六进制 ID。";
  if (draft.targetKind === "existing_conversation" && (!refId(draft.projectId) || !refId(draft.conversationId))) return "请填写有效的项目与会话引用。";
  if (draft.modelRef !== "" && !text(draft.modelRef, 256)) return "模型引用无效。";
  const timing = buildTiming(draft.timing);
  if (typeof timing === "string") return timing;
  const target: ScheduleDefinitionInput["target"] = draft.targetKind === "existing_conversation"
    ? { kind: "existing_conversation", project_id: draft.projectId, conversation_id: draft.conversationId }
    : { kind: "new_conversation", ...(draft.projectTouched || draft.projectId !== "" ? { project_id: draft.projectId === "" ? null : draft.projectId } : {}) };
  return { title: draft.title, prompt: draft.prompt, target, timing,
    ...(draft.modelTouched ? { model_option_ref: draft.modelRef === "" ? null : draft.modelRef } : {}),
    ...(draft.missedPolicy === "" ? {} : { missed_policy: draft.missedPolicy }),
    ...(draft.enabled === "" ? {} : { enabled: draft.enabled === "true" }) };
}

function ScheduleEditor({ record, directory, workspaceId, resolveSessionLink, disabled, busy, onCancel, onSave }: Readonly<{
  record: ScheduleRecord | null; directory: DirectoryRefs; disabled: boolean; busy: boolean;
  workspaceId: string | null; resolveSessionLink: InteractiveConversationRuntime["resolveSessionLink"];
  onCancel: () => void; onSave: (definition: ScheduleDefinitionInput) => void;
}>) {
  const [draft, setDraft] = useState(() => makeDraft(record));
  const [error, setError] = useState<string | null>(null);
  const [resolvingLink, setResolvingLink] = useState(false);
  const linkSequence = useRef(0);
  useEffect(() => () => { linkSequence.current++; }, [workspaceId, resolveSessionLink]);
  const projectList = useId();
  const conversationList = useId();
  const timing = draft.timing;
  const calendar = timing.kind !== "once" && timing.kind !== "interval";
  const instant = calendar ? null : absoluteValue(timing.kind === "once" ? timing.once : timing.start, timing.clock);
  function patch(value: Partial<ScheduleDraft>) { setError(null); setDraft((current) => ({ ...current, ...value })); }
  function cancelLinkRead() { linkSequence.current++; setResolvingLink(false); }
  function changeConversation(value: string) {
    const generation = ++linkSequence.current;
    setResolvingLink(false);
    if (value.length > WORKBENCH_LINK_LIMIT) {
      patch({ conversationId: "" });
      setError("此对话引用过长，请重新复制对话链接或选择会话。");
      return;
    }
    const reference = value.trim();
    if (!looksLikeWorkbenchConversationLink(reference)) {
      const conversationId = workbenchConversationId(reference) ?? reference;
      const selected = directory.sessions.find((session) => session.state === "open" && session.session.conversation_id === conversationId && refId(session.project_id));
      patch({ conversationId, ...(selected ? { projectId: selected.project_id, projectTouched: true } : {}) });
      return;
    }
    patch({ conversationId: reference });
    const target = parseWorkbenchConversationLink(reference);
    if (target === null) { setError("此对话链接不完整或已损坏，请重新复制。"); return; }
    if ("workspace" in target && target.workspace !== workspaceId) { setError("该对话链接不属于当前工作区。"); return; }
    if (resolveSessionLink === undefined || workspaceId === null) { setError("当前无法核对对话链接，请从列表选择会话。"); return; }
    setResolvingLink(true);
    void resolveSessionLink(reference, workspaceId).then((session) => {
      if (linkSequence.current !== generation) return;
      setResolvingLink(false);
      patch({ conversationId: session.session.conversation_id, projectId: session.project_id, projectTouched: true });
    }, () => {
      if (linkSequence.current !== generation) return;
      setResolvingLink(false);
      setError("未能核对这个对话链接。链接可能已失效，或当前无法访问该会话。");
    });
  }
  function patchTiming(value: Partial<TimingDraft>) { setError(null); setDraft((current) => ({ ...current, timing: { ...current.timing, ...value } })); }
  function changeClock(clock: Clock) {
    const convert = (value: string) => {
      if (value === "") return "";
      const milliseconds = absoluteValue(value, timing.clock);
      if (milliseconds === null) return null;
      const converted = absoluteInput(milliseconds, clock);
      return absoluteValue(converted, clock) === milliseconds ? converted : null;
    };
    const once = convert(timing.once), start = convert(timing.start);
    if (once === null || start === null) { setError("时间无效或不唯一，不能切换时间基准。请使用 UTC。"); return; }
    patchTiming({ clock, once, start });
  }
  return <form className="interactive-schedules__editor" aria-label={record === null ? "新建定时任务" : "编辑定时任务"} noValidate onSubmit={(event) => {
    event.preventDefault();
    if (disabled || resolvingLink) return;
    const result = definitionFromDraft(draft);
    if (typeof result === "string") setError(result); else onSave(result);
  }}>
    {record !== null ? <div className="interactive-schedules__editor-heading"><h2>{record.definition.title}</h2><span>版本 {record.revision}</span></div> : null}
    <fieldset disabled={disabled} className="interactive-schedules__fields">
      <label className="interactive-schedules__field interactive-schedules__wide"><span>任务名称</span><input aria-label="任务名称" autoFocus maxLength={256} value={draft.title} onChange={(event) => patch({ title: event.currentTarget.value })} /></label>
      <label className="interactive-schedules__field interactive-schedules__wide"><span>提示词</span><textarea aria-label="提示词" rows={4} value={draft.prompt} onChange={(event) => patch({ prompt: event.currentTarget.value })} /></label>
      <label className="interactive-schedules__field"><span>会话目标</span><select aria-label="会话目标" value={draft.targetKind} onChange={(event) => {
        cancelLinkRead();
        patch({ targetKind: event.currentTarget.value === "existing_conversation" ? "existing_conversation" : "new_conversation" });
      }}>
        <option value="new_conversation">新会话</option><option value="existing_conversation">已有会话</option>
      </select></label>
      <label className="interactive-schedules__field"><span>{draft.targetKind === "new_conversation" ? "项目引用（可空）" : "项目引用"}</span>
        <input aria-label="项目引用" list={projectList} value={draft.projectId} placeholder={draft.targetKind === "new_conversation" ? "默认项目" : "项目 ID"}
          onChange={(event) => { cancelLinkRead(); patch({ projectId: event.currentTarget.value, projectTouched: true }); }} />
        <datalist id={projectList}>{directory.projects.filter((project) => refId(project.project_id)).map((project) => <option key={project.project_id} value={project.project_id} label={project.title} />)}</datalist>
      </label>
      {draft.targetKind === "existing_conversation" ? <label className="interactive-schedules__field"><span>会话引用</span>
        <input aria-label="会话引用" list={conversationList} value={draft.conversationId} placeholder="会话 ID 或对话链接"
          onChange={(event) => changeConversation(event.currentTarget.value)} />
        <datalist id={conversationList}>{directory.sessions.filter((session) => session.state === "open" && refId(session.project_id) && refId(session.session.conversation_id))
          .map((session) => <option key={`${session.project_id}/${session.session.conversation_id}`} value={session.session.conversation_id} label={session.title} />)}</datalist>
      </label> : null}
      <label className="interactive-schedules__field"><span>模型引用（可空）</span><input aria-label="模型引用" value={draft.modelRef} maxLength={512} placeholder="默认模型"
        onChange={(event) => patch({ modelRef: event.currentTarget.value, modelTouched: true })} /></label>
      <label className="interactive-schedules__field"><span>重复方式</span><select aria-label="重复方式" value={timing.kind} onChange={(event) => {
        const kind = (Object.keys(timingLabels) as TimingKind[]).find((entry) => entry === event.currentTarget.value);
        if (kind) patchTiming({ kind });
      }}>{(Object.keys(timingLabels) as TimingKind[]).map((kind) => <option key={kind} value={kind}>{timingLabels[kind]}</option>)}</select></label>
      {!calendar ? <>
        <label className="interactive-schedules__field"><span>时间基准</span><select aria-label="时间基准" value={timing.clock} onChange={(event) => changeClock(event.currentTarget.value === "local" ? "local" : "utc")}><option value="utc">UTC</option><option value="local">本机时间</option></select></label>
        <label className="interactive-schedules__field"><span>{timing.kind === "once" ? "执行时间" : "开始时间"}（{timing.clock === "utc" ? "UTC" : "本机"}）</span>
          <input type="datetime-local" step="0.001" aria-label={timing.kind === "once" ? "执行时间" : "开始时间"} value={timing.kind === "once" ? timing.once : timing.start}
            onChange={(event) => patchTiming(timing.kind === "once" ? { once: event.currentTarget.value } : { start: event.currentTarget.value })} />
        </label>
        {timing.kind === "interval" ? <label className="interactive-schedules__field"><span>间隔（秒）</span><input aria-label="间隔秒数" type="number" min={60} step={1} value={timing.seconds} onChange={(event) => patchTiming({ seconds: event.currentTarget.value })} /></label> : null}
        <div className="interactive-schedules__field"><span>对应 UTC</span><output aria-label="对应 UTC">{instant === null ? "—" : utcLabel(instant)}</output></div>
      </> : <>
        <label className="interactive-schedules__field"><span>时区</span><input aria-label="时区" value={timing.timezone} placeholder="Asia/Shanghai" onChange={(event) => patchTiming({ timezone: event.currentTarget.value })} /></label>
        <label className="interactive-schedules__field"><span>本地时间</span><input aria-label="本地时间" type="time" step={60} value={timing.localTime} onChange={(event) => patchTiming({ localTime: event.currentTarget.value })} /></label>
        {timing.kind === "weekly" ? <div className="interactive-schedules__field"><span>星期</span><div className="interactive-schedules__weekdays">{[0, 1, 2, 3, 4, 5, 6].map((day) => <label key={day} className="interactive-schedules__weekday">
          <input type="checkbox" aria-label={weekdayLabels[day]} checked={timing.weekdays.includes(day)} onChange={(event) => patchTiming({ weekdays: event.currentTarget.checked ? [...timing.weekdays, day] : timing.weekdays.filter((entry) => entry !== day) })} /><span>{weekdayLabels[day]}</span>
        </label>)}</div></div> : null}
        {timing.kind === "monthly" ? <label className="interactive-schedules__field"><span>每月日期</span><input aria-label="每月日期" type="number" min={1} max={31} step={1} value={timing.monthlyDay} onChange={(event) => patchTiming({ monthlyDay: event.currentTarget.value })} /></label> : null}
        {timing.kind === "yearly" ? <>
          <label className="interactive-schedules__field"><span>月份</span><input aria-label="月份" type="number" min={1} max={12} step={1} value={timing.month} onChange={(event) => patchTiming({ month: event.currentTarget.value })} /></label>
          <label className="interactive-schedules__field"><span>每年日期</span><input aria-label="每年日期" type="number" min={1} max={31} step={1} value={timing.yearlyDay} onChange={(event) => patchTiming({ yearlyDay: event.currentTarget.value })} /></label>
        </> : null}
      </>}
      <label className="interactive-schedules__field"><span>错过处理</span><select aria-label="错过处理" value={draft.missedPolicy} onChange={(event) => patch({ missedPolicy: event.currentTarget.value as ScheduleDraft["missedPolicy"] })}>
        {record === null ? <option value="">使用默认</option> : null}<option value="skip">跳过</option><option value="latest">最近一次</option>
      </select></label>
      <label className="interactive-schedules__field"><span>任务状态</span><select aria-label="任务状态" value={draft.enabled} onChange={(event) => patch({ enabled: event.currentTarget.value as ScheduleDraft["enabled"] })}>
        {record === null ? <option value="">使用默认</option> : null}<option value="true">启用</option><option value="false">暂停</option>
      </select></label>
    </fieldset>
    {error !== null ? <p className="interactive-schedules__state" role="alert">{error}</p> : null}
    <footer className="interactive-schedules__footer"><button type="button" className="interactive-schedules__button" disabled={busy} onClick={onCancel}>取消</button>
      <button type="submit" className="interactive-schedules__button interactive-schedules__save" disabled={disabled || resolvingLink}>保存任务</button></footer>
  </form>;
}
