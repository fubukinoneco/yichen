import {
  Archive,
  Check,
  Plus,
  RefreshCw,
  RotateCcw,
  Save,
  X,
} from "lucide-react";
import {
  type FormEvent,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import type {
  PlanningItem,
  PlanningItemKind,
} from "../../../../../.tmp/yichen-contracts/index.js";
import type { PlanningReadonly, PlanningRuntimePort } from "./api.js";
import {
  PLANNING_KIND_LABELS,
  PLANNING_STATUS_LABELS,
} from "./calendar/items.js";
import {
  createPlanningDraft,
  type PlanningDraft,
  PlanningTimeResolutionRequired,
  planningDraftFromItem,
  planningOffsetLabel,
} from "./draft.js";
import {
  executePlanningMutation,
  isPlanningRevisionConflict,
  PlanningMutationUncertainError,
  planningErrorMessage,
} from "./errors.js";
import {
  finishPlanningOperation,
  subscribePlanningOperationResults,
} from "./pending-operations.js";
import { PlanningRepeatPanel } from "./planning-repeat-panel.js";
import {
  type PlanningSubmission,
  preparePlanningItemAction,
  preparePlanningSubmission,
} from "./submission.js";
import { usePlanningQuery } from "./use-planning-query.js";
import { PlanningTaskTreeEditor } from "./planning-task-tree-editor.js";

export type PlanningEditorTarget =
  | Readonly<{ kind: PlanningItemKind; date: string; parentTaskId?: string }>
  | Readonly<{ itemId: string }>;

export function PlanningEditor(props: Parameters<typeof PlanningBasicEditor>[0]) {
  const itemId = "itemId" in props.target ? props.target.itemId : null;
  const item = usePlanningQuery(props.runtime, `editor-kind:${itemId ?? "new"}`,
    () => props.runtime.get({ item_id: itemId ?? "" }), itemId !== null);
  if (("kind" in props.target && props.target.kind === "task") || item.data?.item.kind === "task") {
    return <PlanningTaskTreeEditor {...props} />;
  }
  return <PlanningBasicEditor {...props} />;
}

function PlanningBasicEditor({
  runtime,
  target,
  date,
  timeZone,
  onClose,
  onSaved,
  onSelectItem,
  onCreateChild,
  navigationRequested = false,
  onNavigationConfirmed,
  onNavigationCancelled,
}: Readonly<{
  runtime: PlanningRuntimePort;
  target: PlanningEditorTarget;
  date: string;
  timeZone: string;
  onClose: () => void;
  onSaved: (item: PlanningReadonly<PlanningItem>) => void;
  onSelectItem?: (itemId: string) => void;
  onCreateChild?: (item: PlanningReadonly<PlanningItem>) => void;
  navigationRequested?: boolean;
  onNavigationConfirmed?: () => void;
  onNavigationCancelled?: () => void;
}>) {
  const itemId = "itemId" in target ? target.itemId : null;
  const initialDate = "date" in target ? target.date : date;
  const initialKind = "kind" in target ? target.kind : "task";
  const parentTaskId =
    "parentTaskId" in target ? (target.parentTaskId ?? "") : "";
  const initialDraft = useMemo(
    () => ({
      ...createPlanningDraft(initialKind, initialDate, timeZone),
      parentTaskId,
    }),
    [initialKind, initialDate, parentTaskId, timeZone],
  );
  const [draft, setDraft] = useState<PlanningDraft>(initialDraft);
  const [original, setOriginal] =
    useState<PlanningReadonly<PlanningItem> | null>(null);
  const [busy, setBusy] = useState(false);
  const [repeatState, setRepeatState] = useState<
    Readonly<{ dirty: boolean; busy: boolean; uncertain: boolean }>
  >({ dirty: false, busy: false, uncertain: false });
  const [error, setError] = useState<unknown>(null);
  const [attempt, setAttempt] = useState<PlanningSubmission | null>(null);
  const attemptRef = useRef(attempt);
  attemptRef.current = attempt;
  const savedCallback = useRef(onSaved);
  savedCallback.current = onSaved;
  const [timeChoice, setTimeChoice] =
    useState<PlanningTimeResolutionRequired | null>(null);
  const [confirm, setConfirm] = useState<
    "archive" | "discard" | "reload" | "navigate" | null
  >(null);
  const live = useRef(true);
  const busyRef = useRef(false);
  const initialized = useRef(false);
  const dialog = useRef<HTMLDialogElement>(null);
  const titleInput = useRef<HTMLInputElement>(null);
  const query = usePlanningQuery(
    runtime,
    `item:${itemId ?? "new"}`,
    () => runtime.get({ item_id: itemId ?? "" }),
    itemId !== null,
  );
  const parent = usePlanningQuery(
    runtime,
    `item:parent:${draft.parentTaskId}`,
    () => runtime.get({ item_id: draft.parentTaskId }),
    draft.kind === "task" && draft.parentTaskId !== "",
  );

  useEffect(() => {
    live.current = true;
    return () => {
      live.current = false;
    };
  }, []);
  useEffect(
    () =>
      subscribePlanningOperationResults(runtime, (resolution) => {
        if (
          !live.current ||
          busyRef.current ||
          attemptRef.current?.mutationId !== resolution.mutationId
        )
          return;
        attemptRef.current = null;
        setAttempt(null);
        if (resolution.status === "committed") {
          setError(null);
          savedCallback.current(resolution.receipt.item);
        } else setError(resolution.error);
      }),
    [runtime],
  );
  useLayoutEffect(() => {
    const element = dialog.current;
    if (element !== null && !element.open) element.showModal();
    if (itemId === null) titleInput.current?.focus();
    return () => {
      element?.close();
    };
  }, [itemId]);
  useEffect(() => {
    if (query.data === null || initialized.current) return;
    initialized.current = true;
    setOriginal(query.data.item);
    setDraft(planningDraftFromItem(query.data.item, initialDate, timeZone));
  }, [initialDate, query.data, timeZone]);

  const uncertain = error instanceof PlanningMutationUncertainError;
  const frozen = busy || uncertain || repeatState.busy || repeatState.uncertain;
  const archived = original?.effectively_archived ?? false;
  const originalDraft = useMemo(
    () =>
      original === null
        ? initialDraft
        : planningDraftFromItem(original, initialDate, timeZone),
    [initialDate, initialDraft, original, timeZone],
  );
  const basicDirty = JSON.stringify(draft) !== JSON.stringify(originalDraft);
  const dirty = basicDirty || repeatState.dirty;
  const latest = query.data?.item ?? null;
  const hasNewer =
    original !== null && latest !== null && latest.revision > original.revision;
  useEffect(() => {
    if (!navigationRequested || busy || repeatState.busy) return;
    if (dirty || uncertain || repeatState.uncertain) setConfirm("navigate");
    else onNavigationConfirmed?.();
  }, [
    busy,
    dirty,
    navigationRequested,
    onNavigationConfirmed,
    repeatState.busy,
    repeatState.uncertain,
    uncertain,
  ]);

  const change = <Key extends keyof PlanningDraft>(
    key: Key,
    value: PlanningDraft[Key],
  ) => {
    setDraft((previous) => ({
      ...previous,
      [key]: value,
      ...([
        "startDate",
        "startTime",
        "endDate",
        "endTime",
        "timeZone",
        "scheduleMode",
      ].includes(key)
        ? { startChoiceMs: null, endChoiceMs: null }
        : {}),
    }));
    setAttempt(null);
    setTimeChoice(null);
    setError(null);
  };
  const perform = async (
    action: "save" | "complete" | "archive" | "restore" | "reopen",
    reuse = false,
  ) => {
    if (busyRef.current) return;
    busyRef.current = true;
    setBusy(true);
    setError(null);
    setTimeChoice(null);
    setConfirm(null);
    try {
      const submission =
        reuse && attempt !== null
          ? attempt
          : action === "save"
            ? await preparePlanningSubmission(runtime, draft, original)
            : original === null
              ? null
              : preparePlanningItemAction(runtime, original, action);
      if (submission !== null) {
        attemptRef.current = submission;
        setAttempt(submission);
        const receipt = await executePlanningMutation(
          runtime,
          submission.mutationId,
          submission.action,
          submission.send,
        );
        if (live.current) {
          setAttempt(null);
          setError(null);
          savedCallback.current(receipt.item);
        }
      }
    } catch (failure) {
      if (live.current) {
        setError(failure);
        if (failure instanceof PlanningTimeResolutionRequired)
          setTimeChoice(failure);
        if (!(failure instanceof PlanningMutationUncertainError)) {
          attemptRef.current = null;
          setAttempt(null);
        }
        if (isPlanningRevisionConflict(failure)) query.refresh();
      }
    } finally {
      busyRef.current = false;
      if (live.current) setBusy(false);
    }
  };
  const queryOutcome = async () => {
    if (attempt === null || busyRef.current) return;
    busyRef.current = true;
    setBusy(true);
    try {
      const result = await runtime.operationGet({
        mutation_id: attempt.mutationId,
      });
      if (
        live.current &&
        result.receipt !== null &&
        result.receipt.action === attempt.action &&
        result.receipt.mutation_id === attempt.mutationId
      ) {
        finishPlanningOperation(runtime, attempt.mutationId, {
          mutationId: attempt.mutationId,
          status: "committed",
          receipt: result.receipt,
        });
        setError(null);
        setAttempt(null);
        savedCallback.current(result.receipt.item);
      }
    } catch (failure) {
      if (live.current)
        setError(
          new PlanningMutationUncertainError(attempt.mutationId, failure),
        );
    } finally {
      busyRef.current = false;
      if (live.current) setBusy(false);
    }
  };
  const close = () => {
    if (busy || repeatState.busy) return;
    if (dirty || uncertain || repeatState.uncertain) setConfirm("discard");
    else onClose();
  };
  const reload = () => {
    if (latest === null) return;
    setOriginal(latest);
    setDraft(planningDraftFromItem(latest, initialDate, timeZone));
    setAttempt(null);
    setError(null);
    setConfirm(null);
  };
  const submit = (event: FormEvent) => {
    event.preventDefault();
    void perform("save");
  };
  const progress = query.data?.task_progress;
  const percent =
    progress == null || progress.total_leaf_tasks === 0
      ? 0
      : Math.round(
          (100 * progress.completed_leaf_tasks) / progress.total_leaf_tasks,
        );

  return (
    <dialog
      ref={dialog}
      className="planning-editor"
      aria-label={
        itemId === null ? `新建${PLANNING_KIND_LABELS[draft.kind]}` : "记录详情"
      }
      onCancel={(event) => {
        event.preventDefault();
        close();
      }}
    >
      <header className="planning-editor-header">
        <div>
          <span
            className={`planning-kind-label planning-kind-label--${draft.kind}`}
          >
            {PLANNING_KIND_LABELS[draft.kind]}
          </span>
          <h2>
            {itemId === null
              ? parentTaskId !== ""
                ? "新建子任务"
                : `新建${PLANNING_KIND_LABELS[draft.kind]}`
              : "记录详情"}
          </h2>
        </div>
        <button
          type="button"
          className="planning-icon-button"
          title="关闭"
          aria-label="关闭详情"
          disabled={busy || repeatState.busy}
          onClick={close}
        >
          <X size={18} aria-hidden="true" />
        </button>
      </header>
      {itemId !== null && original === null ? (
        <div className="planning-editor-body">
          {query.error !== null ? (
            <p className="planning-error" role="alert">
              {planningErrorMessage(query.error)}
            </p>
          ) : (
            <p className="planning-muted">正在读取</p>
          )}
          <button
            type="button"
            className="planning-button"
            onClick={query.refresh}
            disabled={query.pending}
          >
            <RefreshCw size={15} aria-hidden="true" />
            重试
          </button>
        </div>
      ) : (
        <form className="planning-editor-form" onSubmit={submit}>
          <div className="planning-editor-body">
            {archived ? <p className="planning-notice">已归档</p> : null}
            {hasNewer ? (
              <div className="planning-notice">
                <span>记录已有新版本，你的输入尚未覆盖</span>
                <button
                  type="button"
                  className="planning-text-button"
                  disabled={frozen}
                  onClick={() => setConfirm("reload")}
                >
                  以最新版本重新编辑
                </button>
              </div>
            ) : null}
            {draft.parentTaskId !== "" ? (
              <div className="planning-editor-parent">
                <span>父任务</span>
                <button
                  type="button"
                  className="planning-text-button"
                  disabled={frozen || dirty || onSelectItem === undefined}
                  onClick={() => onSelectItem?.(draft.parentTaskId)}
                >
                  {parent.data?.item.title ?? "正在读取"}
                </button>
              </div>
            ) : null}
            <label className="planning-field">
              标题
              <input
                ref={titleInput}
                required
                maxLength={1024}
                value={draft.title}
                disabled={frozen || archived}
                onChange={(event) => change("title", event.currentTarget.value)}
              />
            </label>
            {draft.kind === "task" ? (
              <label className="planning-field">
                预期截止时间
                <input
                  type="date"
                  value={draft.taskDate}
                  disabled={frozen || archived}
                  onChange={(event) =>
                    change("taskDate", event.currentTarget.value)
                  }
                />
              </label>
            ) : (
              <fieldset
                className="planning-fields"
                disabled={frozen || archived}
              >
                <legend>时间安排</legend>
                <label className="planning-field">
                  安排
                  <select
                    value={draft.scheduleMode}
                    onChange={(event) =>
                      change(
                        "scheduleMode",
                        event.currentTarget
                          .value as PlanningDraft["scheduleMode"],
                      )
                    }
                  >
                    <option value="all_day">全天</option>
                    <option value="timed">指定时间</option>
                  </select>
                </label>
                <div className="planning-field-grid">
                  <label className="planning-field">
                    开始日期
                    <input
                      type="date"
                      required
                      value={draft.startDate}
                      onChange={(event) =>
                        change("startDate", event.currentTarget.value)
                      }
                    />
                  </label>
                  <label className="planning-field">
                    结束日期
                    <input
                      type="date"
                      required
                      min={draft.startDate}
                      value={draft.endDate}
                      onChange={(event) =>
                        change("endDate", event.currentTarget.value)
                      }
                    />
                  </label>
                  {draft.scheduleMode === "timed" ? (
                    <>
                      <label className="planning-field">
                        开始时间
                        <input
                          type="time"
                          required
                          value={draft.startTime}
                          onChange={(event) =>
                            change("startTime", event.currentTarget.value)
                          }
                        />
                      </label>
                      <label className="planning-field">
                        结束时间
                        <input
                          type="time"
                          required
                          value={draft.endTime}
                          onChange={(event) =>
                            change("endTime", event.currentTarget.value)
                          }
                        />
                      </label>
                      <label className="planning-field planning-field--wide">
                        时区
                        <input
                          required
                          value={draft.timeZone}
                          onChange={(event) =>
                            change("timeZone", event.currentTarget.value)
                          }
                        />
                      </label>
                    </>
                  ) : null}
                </div>
              </fieldset>
            )}
            <label className="planning-field">
              备注
              <textarea
                aria-label="备注"
                rows={4}
                maxLength={16384}
                value={draft.notes}
                disabled={frozen || archived}
                onChange={(event) => change("notes", event.currentTarget.value)}
              />
            </label>
            {original?.kind === "task" ? (
              <div className="planning-task-state">
                <span>
                  {PLANNING_STATUS_LABELS[original.task_status ?? "todo"]}
                </span>
                {original.task_has_children && progress != null ? (
                  <span className="planning-task-progress">
                    <b>{percent}%</b>
                    <span
                      role="progressbar"
                      aria-label="任务总进度"
                      aria-valuemin={0}
                      aria-valuemax={100}
                      aria-valuenow={percent}
                    >
                      <i style={{ width: `${percent}%` }} />
                    </span>
                  </span>
                ) : null}
              </div>
            ) : null}
            {original?.kind === "event" && !archived ? (
              <PlanningRepeatPanel
                runtime={runtime}
                item={original}
                date={initialDate}
                timeZone={timeZone}
                disabled={busy || uncertain || basicDirty}
                onStateChange={setRepeatState}
              />
            ) : null}
            {parent.error !== null ? (
              <p className="planning-error" role="alert">
                {planningErrorMessage(parent.error)}
              </p>
            ) : null}
            {error !== null ? (
              <p className="planning-error" role="alert">
                {planningErrorMessage(error)}
              </p>
            ) : null}
            {timeChoice !== null ? (
              <fieldset className="planning-time-choice">
                <legend>
                  {timeChoice.field === "start" ? "开始时刻" : "结束时刻"}
                </legend>
                {timeChoice.candidates.map((candidate) => (
                  <label key={candidate.unix_ms}>
                    <input
                      type="radio"
                      name="planning-time-choice"
                      checked={
                        (timeChoice.field === "start"
                          ? draft.startChoiceMs
                          : draft.endChoiceMs) === candidate.unix_ms
                      }
                      onChange={() => {
                        setDraft((previous) => ({
                          ...previous,
                          [timeChoice.field === "start"
                            ? "startChoiceMs"
                            : "endChoiceMs"]: candidate.unix_ms,
                        }));
                        setError(null);
                      }}
                    />
                    {planningOffsetLabel(candidate.offset_seconds)}
                  </label>
                ))}
              </fieldset>
            ) : null}
            {uncertain && attempt !== null ? (
              <div className="planning-uncertain">
                <code>{attempt.mutationId}</code>
                <div className="planning-actions">
                  <button
                    type="button"
                    className="planning-button"
                    disabled={busy}
                    onClick={() => void queryOutcome()}
                  >
                    <RefreshCw size={15} />
                    查询结果
                  </button>
                  <button
                    type="button"
                    className="planning-button"
                    disabled={busy}
                    onClick={() => void perform("save", true)}
                  >
                    重试同次操作
                  </button>
                </div>
              </div>
            ) : null}
            {confirm !== null ? (
              <div className="planning-confirm" role="alert">
                <p>
                  {confirm === "archive"
                    ? "归档这条记录？"
                    : confirm === "reload"
                      ? "放弃未保存的输入，读取最新版本？"
                      : confirm === "navigate"
                        ? uncertain
                          ? "操作结果尚未确认，仍然切换视图？"
                          : "放弃未保存的输入，切换视图？"
                        : uncertain
                          ? "操作结果尚未确认，仍然关闭详情？"
                          : "放弃未保存的输入？"}
                </p>
                <div className="planning-actions">
                  <button
                    type="button"
                    className="planning-button"
                    onClick={() => {
                      if (confirm === "navigate") onNavigationCancelled?.();
                      setConfirm(null);
                    }}
                  >
                    取消
                  </button>
                  <button
                    type="button"
                    className="planning-button"
                    onClick={() => {
                      if (confirm === "archive") void perform("archive");
                      else if (confirm === "reload") reload();
                      else if (confirm === "navigate")
                        onNavigationConfirmed?.();
                      else onClose();
                    }}
                  >
                    确认
                  </button>
                </div>
              </div>
            ) : null}
          </div>
          <footer className="planning-editor-actions">
            {archived ? (
              original?.archived_at_unix_ms != null ? (
                <button
                  type="button"
                  className="planning-button"
                  disabled={frozen}
                  onClick={() => void perform("restore")}
                >
                  <RotateCcw size={15} />
                  恢复
                </button>
              ) : null
            ) : (
              <>
                <button
                  type="submit"
                  className="planning-button planning-button--primary"
                  disabled={
                    frozen || repeatState.dirty || draft.title.trim() === ""
                  }
                  title={repeatState.dirty ? "先保存重复规则" : undefined}
                >
                  <Save size={15} />
                  {busy ? "正在保存" : "保存"}
                </button>
                {original?.kind === "task" && !original.task_has_children ? (
                  <label className="planning-check-field planning-completion-field">
                    <input
                      type="checkbox"
                      checked={original.task_status === "completed"}
                      disabled={frozen || dirty}
                      onChange={(event) =>
                        void perform(
                          event.currentTarget.checked ? "complete" : "reopen",
                        )
                      }
                    />
                    <Check size={15} />
                    完成
                  </label>
                ) : null}
                {original?.kind === "task" && onCreateChild !== undefined ? (
                  <button
                    type="button"
                    className="planning-button"
                    disabled={frozen || dirty}
                    onClick={() => onCreateChild(original)}
                  >
                    <Plus size={15} />
                    子任务
                  </button>
                ) : null}
                {original !== null ? (
                  <button
                    type="button"
                    className="planning-icon-button"
                    disabled={frozen || dirty}
                    title={dirty ? "先保存修改" : "归档"}
                    aria-label="归档"
                    onClick={() => setConfirm("archive")}
                  >
                    <Archive size={16} />
                  </button>
                ) : null}
              </>
            )}
          </footer>
        </form>
      )}
    </dialog>
  );
}
