import { Pause, Play, RefreshCw, Repeat2, Save, Square } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import type {
  PlanningItem,
  PlanningRecurrencePreviewResult,
  PlanningRecurrenceSeries,
  PlanningRecurrenceState,
} from "../../../../../.tmp/yichen-contracts/index.js";
import {
  createPlanningMutationId,
  type PlanningReadonly,
  type PlanningRuntimePort,
} from "./api.js";
import {
  addPlanningDays,
  createPlanningDateFormatter,
} from "./calendar/dates.js";
import { planningScheduleLabel } from "./calendar/items.js";
import { planningErrorMessage } from "./errors.js";
import {
  createPlanningRepeatDraft,
  PlanningRepeatRuleFields,
  planningRecurrenceWarningLabel,
  planningRepeatDraftFromRule,
  planningRuleFromRepeatDraft,
} from "./repeat-rule.js";
import { usePlanningQuery } from "./use-planning-query.js";
import {
  PlanningResourceMutationFeedback,
  usePlanningResourceMutation,
} from "./use-resource-mutation.js";

export function PlanningRepeatPanel({
  runtime,
  item,
  date,
  timeZone,
  disabled,
  onSeries,
  onStateChange,
}: Readonly<{
  runtime: PlanningRuntimePort;
  item: PlanningReadonly<PlanningItem>;
  date: string;
  timeZone: string;
  disabled: boolean;
  onSeries?: (
    series: PlanningReadonly<PlanningRecurrenceSeries> | null,
  ) => void;
  onStateChange?: (
    state: Readonly<{ dirty: boolean; busy: boolean; uncertain: boolean }>,
  ) => void;
}>) {
  const [draft, setDraft] = useState(() => createPlanningRepeatDraft(date));
  const [preview, setPreview] =
    useState<PlanningReadonly<PlanningRecurrencePreviewResult> | null>(null);
  const [previewError, setPreviewError] = useState<unknown>(null);
  const [previewing, setPreviewing] = useState(false);
  const [confirmStop, setConfirmStop] = useState(false);
  const [baseline, setBaseline] = useState<string | null>(null);
  const [knownRevision, setKnownRevision] = useState<number | null>(null);
  const mutation = usePlanningResourceMutation(runtime);
  const initialized = useRef(false);
  const previewSequence = useRef(0);
  const query = usePlanningQuery(
    runtime,
    `series:${item.item_id}:${date}`,
    () =>
      runtime.recurrenceList({
        archive: "active",
        range: {
          start_date: date,
          end_date: addPlanningDays(date, 7),
          time_zone: timeZone,
        },
        limit: 100,
        item_id: item.item_id,
      }),
  );
  const series =
    query.data?.series.find(
      (candidate) => candidate.item_id === item.item_id,
    ) ?? null;
  useEffect(() => {
    onSeries?.(series);
  }, [onSeries, series]);
  useEffect(() => {
    if (!initialized.current && query.data !== null && !query.pending) {
      initialized.current = true;
      const loaded =
        series === null
          ? createPlanningRepeatDraft(date)
          : planningRepeatDraftFromRule(series.rule, date);
      setDraft(loaded);
      setBaseline(JSON.stringify(loaded));
      setKnownRevision(series?.revision ?? null);
    }
  }, [date, query.data, query.pending, series]);
  useEffect(() => {
    onStateChange?.({
      dirty: baseline !== null && baseline !== JSON.stringify(draft),
      busy: mutation.busy || previewing,
      uncertain: mutation.uncertain,
    });
  }, [
    baseline,
    draft,
    mutation.busy,
    mutation.uncertain,
    onStateChange,
    previewing,
  ]);
  useEffect(
    () => () => {
      previewSequence.current += 1;
    },
    [],
  );
  const frozen = disabled || mutation.frozen || query.pending || previewing;
  const makePreview = async () => {
    if (item.schedule === null || previewing) return;
    const sequence = ++previewSequence.current;
    setPreviewing(true);
    setPreviewError(null);
    try {
      const rule = planningRuleFromRepeatDraft(draft);
      const zone =
        item.schedule.kind === "timed"
          ? item.schedule.time_zone
          : (series?.time_zone ?? timeZone);
      const result = await runtime.recurrencePreview({
        rule,
        anchor_schedule: item.schedule,
        time_zone: zone,
        range: {
          start_date: date,
          end_date: addPlanningDays(
            date,
            rule.kind === "interval" && rule.frequency === "yearly"
              ? 366 * 6
              : rule.kind === "interval" &&
                  (rule.frequency === "hourly" || rule.frequency === "minutely")
                ? 7
                : 366,
          ),
          time_zone: zone,
        },
        limit: 6,
      });
      if (sequence === previewSequence.current) setPreview(result);
    } catch (error) {
      if (sequence === previewSequence.current) setPreviewError(error);
    } finally {
      if (sequence === previewSequence.current) setPreviewing(false);
    }
  };
  const save = async () => {
    if (item.schedule === null || frozen) return;
    try {
      const request = {
        mutation_id: createPlanningMutationId(),
        item_id: item.item_id,
        expected_series_revision: knownRevision,
        rule: planningRuleFromRepeatDraft(draft),
        anchor_schedule: item.schedule,
        time_zone:
          item.schedule.kind === "timed"
            ? item.schedule.time_zone
            : (series?.time_zone ?? timeZone),
      };
      await mutation.execute(
        {
          mutationId: request.mutation_id,
          operation: "planning.recurrence.set",
          label: "修改重复规则",
          send: () => runtime.recurrenceSet(request),
          lookup: () =>
            runtime.scheduleOperationGet({ mutation_id: request.mutation_id }),
        },
        () => {
          initialized.current = false;
          query.refresh();
          setPreview(null);
          setBaseline(JSON.stringify(draft));
        },
      );
    } catch (error) {
      setPreviewError(error);
    }
  };
  const changeState = async (state: PlanningRecurrenceState) => {
    if (series === null || frozen) return;
    const request = {
      mutation_id: createPlanningMutationId(),
      series_id: series.series_id,
      expected_revision: series.revision,
      state,
    };
    await mutation.execute(
      {
        mutationId: request.mutation_id,
        operation: "planning.recurrence.state",
        label: "调整重复状态",
        send: () => runtime.recurrenceState(request),
        lookup: () =>
          runtime.scheduleOperationGet({ mutation_id: request.mutation_id }),
      },
      () => {
        initialized.current = false;
        setConfirmStop(false);
        query.refresh();
      },
    );
  };
  return (
    <details className="planning-advanced planning-repeat-panel">
      <summary>
        <Repeat2 size={14} aria-hidden="true" />
        重复
        {series === null
          ? ""
          : series.state === "active"
            ? " · 启用"
            : series.state === "paused"
              ? " · 已暂停"
              : " · 已停止"}
      </summary>
      {item.schedule === null ? (
        <p className="planning-muted">尚未安排时间</p>
      ) : (
        <>
          <PlanningRepeatRuleFields
            value={draft}
            disabled={frozen || query.data === null}
            onChange={(value) => {
              setDraft(value);
              setPreview(null);
              setPreviewError(null);
            }}
          />
          <div className="planning-actions">
            <button
              type="button"
              className="planning-button"
              disabled={frozen || previewing}
              onClick={() => void makePreview()}
            >
              <RefreshCw size={14} />
              预览日期
            </button>
            <button
              type="button"
              className="planning-button"
              disabled={frozen || query.data === null}
              onClick={() => void save()}
            >
              <Save size={14} />
              保存重复
            </button>
            {series !== null && series.state !== "stopped" ? (
              <>
                <button
                  type="button"
                  className="planning-icon-button"
                  title={series.state === "active" ? "暂停整组" : "恢复整组"}
                  aria-label={
                    series.state === "active" ? "暂停整组" : "恢复整组"
                  }
                  disabled={frozen}
                  onClick={() =>
                    void changeState(
                      series.state === "active" ? "paused" : "active",
                    )
                  }
                >
                  {series.state === "active" ? (
                    <Pause size={14} />
                  ) : (
                    <Play size={14} />
                  )}
                </button>
                <button
                  type="button"
                  className="planning-icon-button"
                  title="停止整组"
                  aria-label="停止整组"
                  disabled={frozen}
                  onClick={() => setConfirmStop(true)}
                >
                  <Square size={14} />
                </button>
              </>
            ) : null}
          </div>
          {preview !== null ? (
            <ul className="planning-preview-list">
              {preview.schedules.map((schedule) => (
                <li key={JSON.stringify(schedule)}>
                  {schedule.kind === "all_day"
                    ? schedule.start_date
                    : createPlanningDateFormatter(schedule.time_zone)(
                        schedule.start_unix_ms,
                      ).date}{" "}
                  · {planningScheduleLabel(schedule)}
                </li>
              ))}
              {preview.schedules.length === 0 ? <li>范围内暂无发生</li> : null}
              {preview.warning_codes.length > 0 ? (
                <li className="planning-notice">
                  {preview.warning_codes
                    .map(planningRecurrenceWarningLabel)
                    .join("；")}
                </li>
              ) : null}
            </ul>
          ) : null}
        </>
      )}
      {query.error !== null ? (
        <p className="planning-error" role="alert">
          {planningErrorMessage(query.error)}{" "}
          <button
            type="button"
            className="planning-text-button"
            onClick={query.refresh}
          >
            重试
          </button>
        </p>
      ) : null}
      {previewError !== null ? (
        <p className="planning-error" role="alert">
          {planningErrorMessage(previewError)}
        </p>
      ) : null}
      <PlanningResourceMutationFeedback state={mutation} />
      {confirmStop ? (
        <div className="planning-confirm" role="alert">
          <p>停止后续重复？已发生记录将保留。</p>
          <div className="planning-actions">
            <button
              type="button"
              className="planning-button"
              onClick={() => setConfirmStop(false)}
            >
              取消
            </button>
            <button
              type="button"
              className="planning-button"
              disabled={mutation.frozen}
              onClick={() => void changeState("stopped")}
            >
              停止整组
            </button>
          </div>
        </div>
      ) : null}
    </details>
  );
}
