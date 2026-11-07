import { RefreshCw, RotateCcw, Save, SkipForward, X } from "lucide-react";
import { type FormEvent, useEffect, useRef, useState } from "react";
import type {
  PlanningOccurrence,
  PlanningSchedule,
} from "../../../../../.tmp/yichen-contracts/index.js";
import {
  createPlanningMutationId,
  type PlanningReadonly,
  type PlanningRuntimePort,
} from "./api.js";
import {
  createPlanningDraft,
  type PlanningDraft,
  PlanningTimeResolutionRequired,
  planningDraftFromItem,
  planningOffsetLabel,
  planningScheduleFromDraft,
} from "./draft.js";
import { planningErrorMessage } from "./errors.js";
import type { PlanningResourceReceipt } from "./resource-operations.js";
import { usePlanningQuery } from "./use-planning-query.js";
import {
  PlanningResourceMutationFeedback,
  usePlanningResourceMutation,
} from "./use-resource-mutation.js";

export function PlanningOccurrenceEditor({
  runtime,
  occurrence,
  date,
  timeZone,
  onClose,
  onSaved,
  onSelectSeries,
  navigationRequested = false,
  onNavigationConfirmed,
  onNavigationCancelled,
}: Readonly<{
  runtime: PlanningRuntimePort;
  occurrence: PlanningReadonly<PlanningOccurrence>;
  date: string;
  timeZone: string;
  onClose: () => void;
  onSaved: (receipt: PlanningResourceReceipt) => void;
  onSelectSeries: (itemId: string) => void;
  navigationRequested?: boolean;
  onNavigationConfirmed?: () => void;
  onNavigationCancelled?: () => void;
}>) {
  const [draft, setDraft] = useState(() =>
    createPlanningDraft(occurrence.kind, date, timeZone),
  );
  const [baseline, setBaseline] = useState<PlanningDraft | null>(null);
  const [error, setError] = useState<unknown>(null);
  const [preparing, setPreparing] = useState(false);
  const working = useRef(false);
  const active = useRef(true);
  const [timeChoice, setTimeChoice] =
    useState<PlanningTimeResolutionRequired | null>(null);
  const [confirm, setConfirm] = useState<
    "discard" | "skip" | "navigate" | null
  >(null);
  const dialog = useRef<HTMLDialogElement>(null);
  const initialized = useRef(false);
  const mutation = usePlanningResourceMutation(runtime);
  const parent = usePlanningQuery(
    runtime,
    `occurrence:parent:${occurrence.item_id}`,
    () => runtime.get({ item_id: occurrence.item_id }),
  );
  useEffect(() => {
    active.current = true;
    const node = dialog.current;
    node?.showModal();
    return () => {
      active.current = false;
      node?.close();
    };
  }, []);
  useEffect(() => {
    if (!initialized.current && parent.data !== null) {
      initialized.current = true;
      const value = planningDraftFromItem(
        { ...parent.data.item, schedule: occurrence.schedule },
        date,
        timeZone,
      );
      setDraft(value);
      setBaseline(value);
    }
  }, [date, occurrence.schedule, parent.data, timeZone]);
  const dirty =
    baseline !== null && JSON.stringify(baseline) !== JSON.stringify(draft);
  useEffect(() => {
    if (!navigationRequested || mutation.busy || preparing) return;
    if (dirty || mutation.uncertain) setConfirm("navigate");
    else onNavigationConfirmed?.();
  }, [
    dirty,
    mutation.busy,
    preparing,
    mutation.uncertain,
    navigationRequested,
    onNavigationConfirmed,
  ]);
  const close = () => {
    if (mutation.busy || working.current) return;
    if (dirty || mutation.uncertain) setConfirm("discard");
    else onClose();
  };
  const change = <Key extends keyof PlanningDraft>(
    key: Key,
    value: PlanningDraft[Key],
  ) => {
    setDraft((current) => ({
      ...current,
      [key]: value,
      startChoiceMs: null,
      endChoiceMs: null,
    }));
    setError(null);
    setTimeChoice(null);
  };
  const perform = async (action: "reopen" | "skip" | "reschedule") => {
    if (working.current || mutation.frozen || parent.data === null) return;
    working.current = true;
    setPreparing(true);
    setError(null);
    try {
      let schedule: PlanningSchedule | null = null;
      if (action === "reschedule")
        schedule = await planningScheduleFromDraft(runtime, draft, {
          ...parent.data.item,
          schedule: occurrence.schedule,
        });
      if (!active.current) return;
      const request = {
        mutation_id: createPlanningMutationId(),
        series_id: occurrence.series_id,
        occurrence_id: occurrence.occurrence_id,
        expected_revision: occurrence.revision,
        action,
        original_schedule: { ...occurrence.original_schedule },
        schedule,
      };
      await mutation.execute(
        {
          mutationId: request.mutation_id,
          operation: "planning.occurrence.change",
          label: "修改本次发生",
          send: () => runtime.occurrenceChange(request),
          lookup: () =>
            runtime.scheduleOperationGet({ mutation_id: request.mutation_id }),
        },
        onSaved,
      );
    } catch (failure) {
      if (!active.current) return;
      setError(failure);
      if (failure instanceof PlanningTimeResolutionRequired)
        setTimeChoice(failure);
    } finally {
      working.current = false;
      if (active.current) setPreparing(false);
    }
  };
  const submit = (event: FormEvent) => {
    event.preventDefault();
    void perform("reschedule");
  };
  const frozen = mutation.frozen || preparing || baseline === null;
  return (
    <dialog
      ref={dialog}
      className="planning-editor"
      aria-label="本次发生详情"
      onCancel={(event) => {
        event.preventDefault();
        close();
      }}
    >
      <header className="planning-editor-header">
        <div>
          <span className="planning-kind-label">
            {occurrence.status === "skipped" ? "本次已跳过" : "本次待处理"}
          </span>
          <h2>{occurrence.title}</h2>
        </div>
        <button
          type="button"
          className="planning-icon-button"
          title="关闭"
          aria-label="关闭本次详情"
          disabled={mutation.busy || preparing}
          onClick={close}
        >
          <X size={18} />
        </button>
      </header>
      <form className="planning-editor-form" onSubmit={submit}>
        <div className="planning-editor-body">
          <fieldset className="planning-fields" disabled={frozen}>
            <label className="planning-field">
              安排
              <select
                value={draft.scheduleMode}
                onChange={(event) =>
                  change(
                    "scheduleMode",
                    event.currentTarget.value as "all_day" | "timed",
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
          <button
            type="button"
            className="planning-text-button"
            disabled={frozen || dirty}
            onClick={() => onSelectSeries(occurrence.item_id)}
          >
            整组详情
          </button>
          {parent.error !== null ? (
            <p className="planning-error" role="alert">
              {planningErrorMessage(parent.error)}{" "}
              <button
                type="button"
                className="planning-text-button"
                onClick={parent.refresh}
              >
                <RefreshCw size={14} />
                重试
              </button>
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
                    checked={
                      (timeChoice.field === "start"
                        ? draft.startChoiceMs
                        : draft.endChoiceMs) === candidate.unix_ms
                    }
                    onChange={() => {
                      setDraft((current) => ({
                        ...current,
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
          <PlanningResourceMutationFeedback state={mutation} />
          {confirm !== null ? (
            <div className="planning-confirm" role="alert">
              <p>
                {confirm === "skip"
                  ? "跳过本次？后续重复不受影响。"
                  : mutation.uncertain
                    ? "操作结果尚未确认，仍然离开？"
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
                    if (confirm === "skip") void perform("skip");
                    else if (confirm === "navigate") onNavigationConfirmed?.();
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
          <button
            type="submit"
            className="planning-button planning-button--primary"
            disabled={frozen || !dirty}
          >
            <Save size={15} />
            保存本次安排
          </button>
          {occurrence.status === "pending" ? (
            <button
              type="button"
              className="planning-icon-button"
              title="跳过本次"
              aria-label="跳过本次"
              disabled={frozen || dirty}
              onClick={() => setConfirm("skip")}
            >
              <SkipForward size={15} />
            </button>
          ) : (
            <button
              type="button"
              className="planning-button"
              disabled={frozen || dirty}
              onClick={() => void perform("reopen")}
            >
              <RotateCcw size={15} />
              重新打开本次
            </button>
          )}
        </footer>
      </form>
    </dialog>
  );
}
