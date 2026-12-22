import { ChevronLeft, ChevronRight, Plus, RefreshCw } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type {
  PlanningItemKind,
  PlanningListFilters,
  PlanningOccurrence,
} from "../../../../../.tmp/yichen-contracts/index.js";
import {
  createPlanningMutationId,
  type PlanningReadonly,
  type PlanningRuntimePort,
  planningPrecondition,
} from "./api.js";
import { PlanningCalendarView, type PlanningCalendarMoveRequest } from "./calendar/calendar-view.js";
import {
  createPlanningDateFormatter,
  navigatePlanningDate,
  type PlanningCalendarView as PlanningCalendarMode,
  planningRangeTitle,
  planningSystemTimeZone,
  planningVisibleRange,
} from "./calendar/dates.js";
import {
  planningCalendarProjection,
  planningOccurrenceCalendarId,
} from "./calendar/occurrences.js";
import { shiftPlanningSchedule } from "./calendar/reschedule.js";
import {
  executePlanningMutation,
  isPlanningRevisionConflict,
  planningErrorMessage,
  planningInputError,
} from "./errors.js";
import { PlanningPendingOperationView } from "./pending-operation-view.js";
import { PlanningAgendaView } from "./planning-agenda.js";
import {
  PlanningEditor,
  type PlanningEditorTarget,
} from "./planning-editor.js";
import {
  PlanningFinanceEditor,
  type PlanningFinanceEditorTarget,
} from "./planning-finance-editor.js";
import {
  PlanningFinancePanel,
  type PlanningFinanceSection,
} from "./planning-finance-panel.js";
import { PlanningListPanel } from "./planning-list-panel.js";
import { PlanningOccurrenceEditor } from "./planning-occurrence-editor.js";
import { PlanningArchivePanel } from "./planning-archive-panel.js";
import { PLANNING_FINANCE_UNFILTERED } from "./finance-projection-model.js";
import { PlanningSettings } from "./planning-settings.js";
import { usePlanningStyleSheet } from "./planning-style.js";
import {
  executePlanningResourceMutation,
} from "./resource-operations.js";
import { usePlanningList } from "./use-planning-list.js";
import { usePlanningQuery } from "./use-planning-query.js";
import { PlanningResourcePendingView } from "./use-resource-mutation.js";
import {
  readPlanningViewPreferences,
  writePlanningViewPreferences,
} from "./view-preferences.js";
import { planningRuntimeViewKey } from "./view-scope.js";

export type PlanningOpenTarget =
  | Readonly<{ itemId: string; view?: "tasks" | "plans" }>
  | Readonly<{ date: string }>
  | Readonly<{ kind: PlanningItemKind; date?: string; parentTaskId?: string }>
  | Readonly<{ view: PlanningPageTab; financeSection?: PlanningFinanceSection }>
  | Readonly<{ finance: PlanningFinanceEditorTarget }>
  | Readonly<{ occurrence: PlanningReadonly<PlanningOccurrence> }>;

type PlanningPageTab =
  | "calendar"
  | "tasks"
  | "plans"
  | "finance"
  | "archive"
  | "settings";
export type PlanningNewKind = PlanningItemKind | "record" | "budget";
export function planningDefaultNewKind(tab: PlanningPageTab, section: PlanningFinanceSection = "records"): PlanningNewKind {
  return tab === "tasks" ? "task" : tab === "finance" ? section === "budgets" ? "budget" : "record" : "event";
}

export function planningCalendarFilters(
  tab: PlanningPageTab,
  kind: "all" | PlanningItemKind,
  showCompleted: boolean,
): PlanningListFilters {
  return {
    kinds: tab === "plans" ? ["event"] : kind === "all" ? [] : [kind],
    task_statuses: tab === "plans" || showCompleted ? [] : ["todo", "in_progress"],
    archive: "active",
    parent_task_id: null,
    roots_only: false,
    undated_only: false,
  };
}
type PlanningAuxiliaryEditor =
  | Readonly<{ type: "finance"; target: PlanningFinanceEditorTarget }>
  | Readonly<{
      type: "occurrence";
      occurrence: PlanningReadonly<PlanningOccurrence>;
    }>;

export type PlanningPageProps = Readonly<{
  runtime: PlanningRuntimePort;
  timeZone?: string;
  initialDate?: string;
  initialView?: PlanningCalendarMode;
  initialTarget?: PlanningOpenTarget;
  onSendAnalysis?: (text: string) => Promise<boolean>;
}>;

export function planningIsCurrentEditorTarget(
  target: PlanningOpenTarget | undefined,
  editor: PlanningEditorTarget | null,
  auxiliary: PlanningAuxiliaryEditor | null,
  anchor: string,
): boolean {
  if (target === undefined) return false;
  if (editor !== null) {
    if ("itemId" in target && "itemId" in editor)
      return target.itemId === editor.itemId;
    if ("kind" in target && "kind" in editor)
      return (
        target.kind === editor.kind &&
        (target.date ?? anchor) === editor.date &&
        target.parentTaskId === editor.parentTaskId
      );
    return false;
  }
  if (auxiliary === null) return false;
  if ("occurrence" in target && auxiliary.type === "occurrence")
    return (
      target.occurrence.series_id === auxiliary.occurrence.series_id &&
      target.occurrence.occurrence_id === auxiliary.occurrence.occurrence_id
    );
  if ("finance" in target && auxiliary.type === "finance") {
    const next = target.finance;
    const current = auxiliary.target;
    if (next.kind !== current.kind) return false;
    if (next.entityId !== undefined || current.entityId !== undefined)
      return next.entityId === current.entityId;
    return (
      next.date === current.date &&
      next.amount === current.amount &&
      next.currency === current.currency &&
      next.direction === current.direction &&
      next.title === current.title &&
      next.category === current.category
    );
  }
  return false;
}

export function PlanningPage(props: PlanningPageProps) {
  usePlanningStyleSheet();
  return (
    <PlanningPageContent
      key={planningRuntimeViewKey(props.runtime)}
      {...props}
    />
  );
}

function PlanningPageContent({
  runtime,
  timeZone = planningSystemTimeZone(),
  initialDate,
  initialView,
  initialTarget,
  onSendAnalysis,
}: PlanningPageProps) {
  const dateFormatter = useMemo(
    () => createPlanningDateFormatter(timeZone),
    [timeZone],
  );
  const today = dateFormatter(Date.now()).date;
  const preferences = useMemo(
    () => readPlanningViewPreferences(runtime.preferenceScope),
    [runtime.preferenceScope],
  );
  const [anchor, setAnchor] = useState(
    initialTarget !== undefined &&
      "date" in initialTarget &&
      initialTarget.date !== undefined
      ? initialTarget.date
      : (initialDate ?? today),
  );
  const [view, setView] = useState<PlanningCalendarMode>(
    initialView ??
      (initialTarget !== undefined &&
      "date" in initialTarget &&
      !("kind" in initialTarget)
        ? "day"
        : preferences.view),
  );
  const [tab, setTab] = useState<PlanningPageTab>(
    initialTarget !== undefined && "view" in initialTarget
      ? (initialTarget.view ?? "calendar")
      : initialTarget !== undefined &&
          "kind" in initialTarget &&
          initialTarget.kind === "task"
        ? "tasks"
        : "calendar",
  );
  const [kind, setKind] = useState<"all" | "event" | "task">("all");
  const [showCompleted, setShowCompleted] = useState(preferences.showCompleted);
  const [showUnscheduled, setShowUnscheduled] = useState(
    preferences.showUnscheduled,
  );
  const [moveError, setMoveError] = useState<unknown>(null);
  const [moving, setMoving] = useState(false);
  const movingRef = useRef(false);
  const live = useRef(true);
  useEffect(() => {
    live.current = true;
    return () => {
      live.current = false;
    };
  }, []);
  useEffect(
    () =>
      writePlanningViewPreferences(runtime.preferenceScope, {
        view,
        showCompleted,
        showUnscheduled,
      }),
    [runtime.preferenceScope, showCompleted, showUnscheduled, view],
  );
  const [newKind, setNewKind] = useState<PlanningNewKind>(() => planningDefaultNewKind(tab,
    initialTarget !== undefined && "financeSection" in initialTarget ? initialTarget.financeSection : "records"));
  const [auxiliary, setAuxiliary] = useState<PlanningAuxiliaryEditor | null>(
    () =>
      initialTarget !== undefined && "finance" in initialTarget
        ? { type: "finance", target: initialTarget.finance }
        : initialTarget !== undefined && "occurrence" in initialTarget
          ? { type: "occurrence", occurrence: initialTarget.occurrence }
          : null,
  );
  const [financeSection, setFinanceSection] = useState<PlanningFinanceSection>(
    initialTarget !== undefined && "financeSection" in initialTarget
      ? (initialTarget.financeSection ?? "records")
      : "records",
  );
  const [financeDate, setFinanceDate] = useState<string | null>(null);
  useEffect(() => { setNewKind(planningDefaultNewKind(tab, financeSection)); }, [tab, financeSection]);
  const [recurrenceLimit, setRecurrenceLimit] = useState(100);
  const [editor, setEditor] = useState<PlanningEditorTarget | null>(() =>
    initialTarget !== undefined && "itemId" in initialTarget
      ? { itemId: initialTarget.itemId }
      : initialTarget !== undefined && "kind" in initialTarget
        ? {
            kind: initialTarget.kind,
            date: initialTarget.date ?? initialDate ?? today,
            ...(initialTarget.parentTaskId === undefined
              ? {}
              : { parentTaskId: initialTarget.parentTaskId }),
          }
        : null,
  );
  const [navigation, setNavigation] = useState<Readonly<{
    target: PlanningOpenTarget | undefined;
  }> | null>(null);
  const navigationRef = useRef(navigation);
  const queueNavigation = useCallback((next: typeof navigation) => {
    navigationRef.current = next;
    setNavigation(next);
  }, []);
  const lastIncoming = useRef(initialTarget);
  const range = useMemo(
    () => planningVisibleRange(anchor, view),
    [anchor, view],
  );
  const statuses = showCompleted ? [] : (["todo", "in_progress"] as const);
  const filters = planningCalendarFilters(tab, kind, showCompleted);
  const calendarKind = tab === "plans" ? "event" : kind;
  const showTaskInbox = tab === "calendar" && showUnscheduled;
  const calendarKey = JSON.stringify({ range, timeZone, filters });
  const calendar = usePlanningList(
    runtime,
    calendarKey,
    (cursor) =>
      runtime.calendarList({
        range: {
          start_date: range.startDate,
          end_date: range.endDate,
          time_zone: timeZone,
        },
        page: { cursor, limit: 100 },
        filters,
      }),
    tab === "calendar" || tab === "plans",
  );
  const dateRange = {
    start_date: range.startDate,
    end_date: range.endDate,
    time_zone: timeZone,
  };
  const recurrences = usePlanningQuery(
    runtime,
    `recurrences:${JSON.stringify(dateRange)}:${recurrenceLimit}`,
    () =>
      runtime.recurrenceList({
        archive: "active",
        range: dateRange,
        limit: recurrenceLimit,
        item_id: null,
      }),
    tab === "calendar" || tab === "plans",
  );
  const finances = usePlanningQuery(
    runtime,
    `calendar:finance:${JSON.stringify(dateRange)}`,
    () => runtime.financeStatistics({ ...PLANNING_FINANCE_UNFILTERED, range: dateRange }),
    tab === "calendar",
  );
  const projection = useMemo(
    () =>
      planningCalendarProjection(
        calendar.data?.items ?? [],
        recurrences.data?.series ?? null,
        recurrences.data?.occurrences ?? [],
        showCompleted,
        calendarKind,
      ),
    [
      calendar.data?.items,
      calendarKind,
      recurrences.data?.occurrences,
      recurrences.data?.series,
      showCompleted,
    ],
  );
  const occurrenceIndex = useMemo(
    () =>
      new Map(
        recurrences.data?.occurrences.map((value) => [
          planningOccurrenceCalendarId(value),
          value,
        ]) ?? [],
      ),
    [recurrences.data?.occurrences],
  );
  const financeIndex = useMemo(
    () =>
      new Map(finances.data?.days.map((value) => [value.date, value]) ?? []),
    [finances.data?.days],
  );
  const tasksFilter: PlanningListFilters = {
    kinds: ["task"],
    task_statuses: [...statuses],
    archive: "active",
    parent_task_id: null,
    roots_only: true,
    undated_only: false,
  };
  const create = useCallback(
    (kindToCreate: PlanningNewKind, date = anchor) => {
      if (
        kindToCreate === "record" ||
        kindToCreate === "budget"
      ) {
        setEditor(null);
        setAuxiliary({ type: "finance", target: { kind: kindToCreate, date } });
      } else {
        setAuxiliary(null);
        if (kindToCreate === "task") setTab("tasks");
        setEditor({ kind: kindToCreate, date });
      }
    },
    [anchor],
  );
  const select = (itemId: string) => {
    const occurrence = occurrenceIndex.get(itemId);
    const target: PlanningOpenTarget =
      occurrence === undefined ? { itemId } : { occurrence };
    if (editor !== null || auxiliary !== null) {
      if (!planningIsCurrentEditorTarget(target, editor, auxiliary, anchor))
        queueNavigation({ target });
      return;
    }
    if (occurrence !== undefined) {
      setEditor(null);
      setAuxiliary({ type: "occurrence", occurrence });
    } else {
      setAuxiliary(null);
      setEditor({ itemId });
    }
  };
  const selectDate = useCallback((date: string) => {
    setAnchor(date);
    setView("day");
  }, []);
  const applyTarget = useCallback(
    (target: PlanningOpenTarget | undefined) => {
      queueNavigation(null);
      setAuxiliary(null);
      if (target !== undefined && "occurrence" in target) {
        setEditor(null);
        setAuxiliary({ type: "occurrence", occurrence: target.occurrence });
        return;
      }
      if (target !== undefined && "finance" in target) {
        setEditor(null);
        setAuxiliary({ type: "finance", target: target.finance });
        return;
      }
      if (target !== undefined && "itemId" in target) {
        if (target.view !== undefined) setTab(target.view);
        setEditor({ itemId: target.itemId });
        return;
      }
      if (target !== undefined && "kind" in target) {
        if (target.parentTaskId !== undefined) {
          setTab("tasks");
          setEditor({
            kind: "task",
            date: target.date ?? anchor,
            parentTaskId: target.parentTaskId,
          });
        } else create(target.kind, target.date ?? anchor);
        return;
      }
      setEditor(null);
      if (target !== undefined && "view" in target) {
        setTab(target.view ?? "calendar");
        setNewKind(planningDefaultNewKind(target.view ?? "calendar",
          target.view === "finance" && "financeSection" in target ? target.financeSection ?? "records" : "records"));
        if (target.view === "finance") {
          setFinanceSection(
            "financeSection" in target
              ? (target.financeSection ?? "records")
              : "records",
          );
          setFinanceDate(null);
        }
        return;
      }
      setTab("calendar");
      if (target !== undefined && "date" in target) selectDate(target.date);
    },
    [anchor, create, queueNavigation, selectDate],
  );
  const requestTarget = (target: PlanningOpenTarget) => {
    if (editor !== null || auxiliary !== null) queueNavigation({ target });
    else applyTarget(target);
  };
  const requestCreate = (kindToCreate: PlanningNewKind, date = anchor) => {
    if (editor !== null || auxiliary !== null) {
      const target: PlanningOpenTarget =
        kindToCreate === "record" ||
        kindToCreate === "budget"
          ? { finance: { kind: kindToCreate, date } }
          : { kind: kindToCreate, date };
      queueNavigation({ target });
    } else create(kindToCreate, date);
  };
  useEffect(() => {
    if (lastIncoming.current === initialTarget) return;
    lastIncoming.current = initialTarget;
    if (planningIsCurrentEditorTarget(initialTarget, editor, auxiliary, anchor))
      return;
    if (editor !== null || auxiliary !== null)
      queueNavigation({ target: initialTarget });
    else applyTarget(initialTarget);
  }, [anchor, applyTarget, auxiliary, editor, initialTarget, queueNavigation]);
  const closeEditor = () => {
    const queued = navigationRef.current;
    if (queued !== null) applyTarget(queued.target);
    else setEditor(null);
  };
  const closeAuxiliary = () => {
    const queued = navigationRef.current;
    if (queued !== null) applyTarget(queued.target);
    else setAuxiliary(null);
  };
  const reschedule = async (request: PlanningCalendarMoveRequest) => {
    if (movingRef.current) return;
    movingRef.current = true;
    setMoving(true);
    setMoveError(null);
    try {
      if (request.isOccurrence) {
        const occurrence = occurrenceIndex.get(request.itemId);
        if (occurrence === undefined || occurrence.revision !== request.revision || occurrence.status !== "pending") {
          throw planningInputError("planning.revision_conflict");
        }
        const item = (await runtime.get({ item_id: occurrence.item_id })).item;
        const schedule = await shiftPlanningSchedule(
          runtime,
          { ...item, schedule: occurrence.schedule },
          request.fromDate,
          request.toDate,
          timeZone,
        );
        const mutationId = createPlanningMutationId();
        const payload = {
          mutation_id: mutationId,
          series_id: occurrence.series_id,
          occurrence_id: occurrence.occurrence_id,
          expected_revision: request.revision,
          original_schedule: { ...occurrence.original_schedule },
          action: "reschedule" as const,
          schedule,
        };
        await executePlanningResourceMutation(runtime, {
          mutationId,
          operation: "planning.occurrence.change",
          label: "改期本次发生",
          send: () => runtime.occurrenceChange(payload),
          lookup: () =>
            runtime.scheduleOperationGet({ mutation_id: mutationId }),
        });
        return;
      }
      const original = (await runtime.get({ item_id: request.itemId })).item;
      if (original.revision !== request.revision)
        throw planningInputError("planning.revision_conflict");
      const mutationId = createPlanningMutationId();
      const precondition = planningPrecondition(original);
      if (original.kind === "task") {
        await executePlanningMutation(runtime, mutationId, "task_update", () =>
          runtime.taskUpdate({
            mutation_id: mutationId,
            precondition,
            title: original.title,
            body: original.body,
            notes: original.notes,
            parent_task_id: original.parent_task_id,
            task_date: request.toDate,
          }),
        );
      } else if (original.kind === "event") {
        const schedule = await shiftPlanningSchedule(
          runtime,
          original,
          request.fromDate,
          request.toDate,
          timeZone,
        );
        await executePlanningMutation(runtime, mutationId, "event_update", () =>
          runtime.eventUpdate({
            mutation_id: mutationId,
            precondition,
            title: original.title,
            notes: original.notes,
            schedule,
          }),
        );
      }
    } catch (error) {
      if (live.current) {
        if (isPlanningRevisionConflict(error)) {
          if (request.isOccurrence) recurrences.refresh();
          else calendar.refresh();
          setMoveError(planningInputError("planning.drag_revision_conflict"));
        } else setMoveError(error);
      }
    } finally {
      movingRef.current = false;
      if (live.current) setMoving(false);
    }
  };

  return (
    <div className="planning-page">
      <div className="planning-page-main">
        <header className="planning-page-heading">
          <h1>计划</h1>
          <div className="planning-create-actions">
            <select
              aria-label="新建类型"
              value={newKind}
              onChange={(event) =>
                setNewKind(event.currentTarget.value as PlanningNewKind)
              }
            >
              <option value="task">任务</option>
              <option value="event">日程</option>
              <option value="record">收支</option>
              <option value="budget">预算</option>
            </select>
            <button
              type="button"
              className="planning-button planning-button--primary"
              onClick={() => requestCreate(newKind)}
            >
              <Plus size={16} aria-hidden="true" />
              新建
            </button>
          </div>
        </header>
        <nav className="planning-page-tabs" aria-label="计划视图">
          {(
            [
              ["calendar", "日历"],
              ["tasks", "任务"],
              ["plans", "计划"],
              ["finance", "收支"],
              ["archive", "归档"],
              ["settings", "设置"],
            ] as const
          ).map(([value, label]) => (
            <button
              key={value}
              type="button"
              aria-current={tab === value ? "page" : undefined}
              onClick={() => requestTarget({ view: value })}
            >
              {label}
            </button>
          ))}
        </nav>
        <PlanningPendingOperationView runtime={runtime} />
        <PlanningResourcePendingView runtime={runtime} />
        {tab === "calendar" || tab === "plans" ? (
          <>
            <div className="planning-calendar-toolbar">
              <div className="planning-date-controls">
                <button
                  type="button"
                  className="planning-icon-button"
                  title="上一段"
                  aria-label="上一段日期"
                  onClick={() =>
                    setAnchor((date) => navigatePlanningDate(date, view, -1))
                  }
                >
                  <ChevronLeft size={17} aria-hidden="true" />
                </button>
                <button
                  type="button"
                  className="planning-icon-button"
                  title="下一段"
                  aria-label="下一段日期"
                  onClick={() =>
                    setAnchor((date) => navigatePlanningDate(date, view, 1))
                  }
                >
                  <ChevronRight size={17} aria-hidden="true" />
                </button>
                <button
                  type="button"
                  className="planning-button"
                  onClick={() => setAnchor(today)}
                >
                  今天
                </button>
                <h2>{planningRangeTitle(anchor, view)}</h2>
                <input
                  type="date"
                  aria-label="跳转日期"
                  value={anchor}
                  onChange={(event) => {
                    if (event.currentTarget.value !== "")
                      setAnchor(event.currentTarget.value);
                  }}
                />
              </div>
              <fieldset className="planning-view-segment" aria-label="日历范围">
                {(
                  [
                    ["day", "日"],
                    ["week", "周"],
                    ["month", "月"],
                  ] as const
                ).map(([value, label]) => (
                  <button
                    type="button"
                    key={value}
                    aria-pressed={view === value}
                    onClick={() => setView(value)}
                  >
                    {label}
                  </button>
                ))}
              </fieldset>
            </div>
            <div className="planning-filter-bar">
              <select
                aria-label="记录类型"
                value={calendarKind}
                disabled={tab === "plans"}
                onChange={(event) =>
                  setKind(event.currentTarget.value as typeof kind)
                }
              >
                <option value="all">日程与任务</option>
                <option value="event">日程</option>
                <option value="task">任务</option>
              </select>
              <label>
                <input
                  type="checkbox"
                  checked={showCompleted}
                  disabled={tab === "plans"}
                  onChange={(event) =>
                    setShowCompleted(event.currentTarget.checked)
                  }
                />
                已完成
              </label>
              <label>
                <input
                  type="checkbox"
                  checked={showTaskInbox}
                  disabled={tab === "plans"}
                  onChange={(event) =>
                    setShowUnscheduled(event.currentTarget.checked)
                  }
                />
                无日期任务
              </label>
              <div className="planning-calendar-refresh">
                <span className="planning-time-zone">{timeZone}</span>
                <button
                  type="button"
                  className="planning-icon-button"
                  title="刷新"
                  aria-label="刷新日历"
                  disabled={calendar.pending}
                  onClick={() => {
                    calendar.refresh();
                    recurrences.refresh();
                    if (tab === "calendar") finances.refresh();
                  }}
                >
                  <RefreshCw size={16} aria-hidden="true" />
                </button>
              </div>
            </div>
            {calendar.error !== null ? (
              <p className="planning-error planning-page-error" role="alert">
                {planningErrorMessage(calendar.error)}
              </p>
            ) : null}
            {moveError !== null ? (
              <p className="planning-error planning-page-error" role="alert">
                {planningErrorMessage(moveError)}
              </p>
            ) : null}
            {recurrences.error !== null ||
            (tab === "calendar" && finances.error !== null) ? (
              <p className="planning-error planning-page-error" role="alert">
                {planningErrorMessage(
                  recurrences.error ?? (tab === "calendar" ? finances.error : null),
                )}
              </p>
            ) : null}
            <div
              className={`planning-calendar-layout${showTaskInbox ? " with-inbox" : ""}`}
            >
              <div
                className="planning-calendar-scroll"
                aria-busy={calendar.pending || recurrences.pending}
              >
                {tab === "plans" ? (
                  <PlanningAgendaView
                    runtime={runtime}
                    range={range}
                    timeZone={timeZone}
                    items={projection}
                    contentResolved={
                      calendar.data !== null &&
                      recurrences.data !== null &&
                      !calendar.pending &&
                      !recurrences.pending &&
                      calendar.error === null &&
                      recurrences.error === null &&
                      calendar.data.next_cursor === null &&
                      !recurrences.data.has_more
                    }
                    onSelect={select}
                    onCreate={(date) => create("event", date)}
                    resolveItemId={(itemId) =>
                      occurrenceIndex.get(itemId)?.item_id ?? itemId
                    }
                  />
                ) : (
                  <PlanningCalendarView
                    range={range}
                    view={view}
                    anchor={anchor}
                    today={today}
                    timeZone={timeZone}
                    items={projection}
                    selectedDate={anchor}
                    onSelectDate={selectDate}
                    onSelectItem={select}
                    onCreate={(date) => create("event", date)}
                    onReschedule={
                      moving ? undefined : (request) => void reschedule(request)
                    }
                    occurrenceStates={
                      new Map(
                        Array.from(occurrenceIndex, ([id, occurrence]) => [
                          id,
                          occurrence.status,
                        ]),
                      )
                    }
                    dayFooter={(date) => {
                      const summary = financeIndex.get(date);
                      return summary === undefined ? null : (
                        <button
                          type="button"
                          className="planning-calendar-finance"
                          onClick={() => {
                            setFinanceDate(date);
                            setFinanceSection("records");
                            setTab("finance");
                          }}
                          title="查看当天收支"
                        >
                          <span>
                            {summary.totals
                              .map(
                                (total) =>
                                  `${total.currency} -${total.expense} / +${total.income}`,
                              )
                              .join(" · ")}
                          </span>
                        </button>
                      );
                    }}
                  />
                )}
                {(calendar.data === null && calendar.pending) || (recurrences.data === null && recurrences.pending) ? (
                  <p className="planning-loading" role="status">
                    正在读取日历
                  </p>
                ) : null}
                {calendar.data?.next_cursor != null ? (
                  <button
                    type="button"
                    className="planning-button planning-load-more"
                    disabled={calendar.pending}
                    onClick={calendar.loadMore}
                  >
                    显示更多
                  </button>
                ) : null}
                {recurrences.data?.has_more ? (
                  recurrenceLimit < 1000 ? (
                    <button
                      type="button"
                      className="planning-button planning-load-more"
                      disabled={recurrences.pending}
                      onClick={() =>
                        setRecurrenceLimit((limit) =>
                          Math.min(limit + 100, 1000),
                        )
                      }
                    >
                      更多重复安排
                    </button>
                  ) : (
                    <p className="planning-notice">
                      仅显示部分重复安排。缩小日期范围可查看其他日期的安排。
                    </p>
                  )
                ) : null}
              </div>
              {showTaskInbox ? (
                <PlanningListPanel
                  runtime={runtime}
                  title="无日期任务"
                  compact
                  filters={{
                    ...tasksFilter,
                    roots_only: false,
                    undated_only: true,
                  }}
                  onSelect={select}
                  onCreate={() => create("task")}
                />
              ) : null}
            </div>
          </>
        ) : tab === "tasks" ? (
          <>
            <div className="planning-filter-bar">
              <label>
                <input
                  type="checkbox"
                  checked={showCompleted}
                  onChange={(event) =>
                    setShowCompleted(event.currentTarget.checked)
                  }
                />
                已完成
              </label>
            </div>
            <PlanningListPanel
              runtime={runtime}
              title="任务"
              filters={tasksFilter}
              onSelect={select}
              onCreate={() => requestCreate("task")}
              onCreateChild={(parentTaskId) =>
                requestTarget({ kind: "task", date: anchor, parentTaskId })
              }
              {...(editor !== null && "itemId" in editor
                ? { selectedId: editor.itemId }
                : {})}
            />
          </>
        ) : tab === "finance" ? (
          <PlanningFinancePanel
            key={financeDate ?? "natural-month"}
            runtime={runtime}
            today={today}
            {...(financeDate === null ? {} : { initialDateRange: { startDate: financeDate, endDate: financeDate } })}
            timeZone={timeZone}
            initialSection={financeSection}
            onEdit={(target) => setAuxiliary({ type: "finance", target })}
            onSectionChange={setFinanceSection}
            {...(onSendAnalysis === undefined ? {} : { onSendAnalysis })}
          />
        ) : tab === "settings" ? (
          <PlanningSettings
            runtime={runtime}
            preferences={{ view, showCompleted, showUnscheduled }}
            onPreferencesChange={(next) => {
              setView(next.view);
              setShowCompleted(next.showCompleted);
              setShowUnscheduled(next.showUnscheduled);
            }}
          />
        ) : (
          <PlanningArchivePanel runtime={runtime} today={today} timeZone={timeZone} onSelect={select} />
        )}
      </div>
      {editor !== null ? (
        <div className="planning-editor-layer">
          <PlanningEditor
            key={
              "itemId" in editor
                ? editor.itemId
                : `${editor.kind}:${editor.date}:${editor.parentTaskId ?? "root"}`
            }
            runtime={runtime}
            target={editor}
            date={anchor}
            timeZone={timeZone}
            onClose={closeEditor}
            onSaved={closeEditor}
            onSelectItem={select}
            onCreateChild={(item) =>
              setEditor({
                kind: "task",
                date: anchor,
                parentTaskId: item.item_id,
              })
            }
            navigationRequested={navigation !== null}
            onNavigationConfirmed={() => {
              if (navigation !== null) applyTarget(navigation.target);
            }}
            onNavigationCancelled={() => queueNavigation(null)}
          />
        </div>
      ) : null}
      {auxiliary?.type === "finance" ? (
        <PlanningFinanceEditor
          key={`${auxiliary.target.kind}:${auxiliary.target.entityId ?? JSON.stringify(auxiliary.target)}`}
          runtime={runtime}
          target={auxiliary.target}
          date={anchor}
          timeZone={timeZone}
          onClose={closeAuxiliary}
          onSaved={closeAuxiliary}
          navigationRequested={navigation !== null}
          onNavigationConfirmed={() => {
            if (navigation !== null) applyTarget(navigation.target);
          }}
          onNavigationCancelled={() => queueNavigation(null)}
        />
      ) : auxiliary?.type === "occurrence" ? (
        <PlanningOccurrenceEditor
          key={auxiliary.occurrence.occurrence_id}
          runtime={runtime}
          occurrence={auxiliary.occurrence}
          date={anchor}
          timeZone={timeZone}
          onClose={closeAuxiliary}
          onSaved={closeAuxiliary}
          onSelectSeries={select}
          navigationRequested={navigation !== null}
          onNavigationConfirmed={() => {
            if (navigation !== null) applyTarget(navigation.target);
          }}
          onNavigationCancelled={() => queueNavigation(null)}
        />
      ) : null}
    </div>
  );
}
