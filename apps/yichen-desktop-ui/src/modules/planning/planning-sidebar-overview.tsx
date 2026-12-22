import { ArrowUpRight, CalendarDays, ListTodo, RefreshCw } from "lucide-react";
import { type ReactNode, useMemo, useState } from "react";
import type { PlanningRuntimePort } from "./api.js";
import { addPlanningDays, planningDateTitle } from "./calendar/dates.js";
import { planningEntriesByDate } from "./calendar/items.js";
import {
  planningCalendarProjection,
  planningOccurrenceCalendarId,
} from "./calendar/occurrences.js";
import { planningErrorMessage } from "./errors.js";
import type { PlanningOpenTarget } from "./planning-page.js";
import { PlanningSidebarFinance } from "./planning-sidebar-finance.js";
import {
  readPlanningSidebarDays,
  writePlanningSidebarDays,
} from "./sidebar-preferences.js";
import { usePlanningQuery } from "./use-planning-query.js";
import { usePlanningToday } from "./use-planning-today.js";

export function PlanningSidebarOverview({
  runtime,
  timeZone,
  onOpen,
  children,
  pendingOperations,
}: Readonly<{
  runtime: PlanningRuntimePort;
  timeZone: string;
  onOpen: (target?: PlanningOpenTarget) => void;
  children: ReactNode;
  pendingOperations: ReactNode;
}>) {
  const { today, refresh: refreshToday } = usePlanningToday(timeZone);
  const [days, setDays] = useState(() =>
    readPlanningSidebarDays(runtime.preferenceScope),
  );
  const [daysInput, setDaysInput] = useState(String(days));
  const [refreshIndex, setRefreshIndex] = useState(0);
  const dates = useMemo(
    () =>
      Array.from({ length: days + 1 }, (_, index) =>
        addPlanningDays(today, index),
      ),
    [today, days],
  );
  const range = {
    start_date: today,
    end_date: addPlanningDays(today, days + 1),
    time_zone: timeZone,
  };
  const key = JSON.stringify({ range, refreshIndex });
  const calendar = usePlanningQuery(runtime, `sidebar:calendar:${key}`, () =>
    runtime.calendarList({
      range,
      page: { cursor: null, limit: 100 },
      filters: {
        kinds: [],
        task_statuses: [],
        archive: "active",
        parent_task_id: null,
        roots_only: false,
        undated_only: false,
      },
    }),
  );
  const recurrence = usePlanningQuery(
    runtime,
    `sidebar:recurrence:${key}`,
    () => runtime.recurrenceList({ range, limit: 100, item_id: null, archive: "active" }),
  );
  const tasks = usePlanningQuery(runtime, `sidebar:tasks:${refreshIndex}`, () =>
    runtime.itemsList({
      page: { cursor: null, limit: 8 },
      filters: {
        kinds: ["task"],
        task_statuses: [],
        archive: "active",
        parent_task_id: null,
        roots_only: true,
        undated_only: false,
      },
    }),
  );
  const records = usePlanningQuery(runtime, `sidebar:records:${key}`, () =>
    runtime.financeRecordsList({
      range,
      archive: "active",
      direction: null,
      effective_currency: null,
      category: null,
      search: null,
      min_amount: null,
      max_amount: null,
      page: { cursor: null, limit: 50 },
    }),
  );
  const occurrences = useMemo(
    () =>
      new Map(
        (recurrence.data?.occurrences ?? []).map((value) => [
          planningOccurrenceCalendarId(value),
          value,
        ]),
      ),
    [recurrence.data],
  );
  const entries = useMemo(
    () =>
      planningEntriesByDate(
        planningCalendarProjection(
          calendar.data?.items ?? [],
          recurrence.data?.series ?? null,
          recurrence.data?.occurrences ?? [],
          false,
          "all",
        ),
        dates,
        timeZone,
      ),
    [calendar.data, recurrence.data, dates, timeZone],
  );
  const progress = new Map(
    (tasks.data?.task_progress ?? []).map((value) => [value.task_id, value]),
  );
  const calendarPending =
    calendar.pending || recurrence.pending || records.pending;
  const calendarError = calendar.error ?? recurrence.error ?? records.error;
  const calendarMore =
    calendar.data?.next_cursor != null ||
    recurrence.data?.has_more === true ||
    records.data?.next_cursor != null;
  const futureDates = dates
    .slice(1)
    .filter(
      (date) =>
        (entries.get(date)?.length ?? 0) > 0 ||
        records.data?.records.some((record) => record.date === date),
    );
  const dateRows = (date: string, limit: number) => {
    const scheduled = entries.get(date) ?? [];
    const financial =
      records.data?.records.filter((record) => record.date === date) ?? [];
    return (
      <>
        <div className="planning-sidebar-tiles">
          {scheduled.slice(0, limit).map(({ item, timeLabel }) => {
            const occurrence = occurrences.get(item.item_id);
            return (
              <button
                type="button"
                className={`planning-sidebar-tile is-${item.kind}`}
                key={item.item_id}
                onClick={() =>
                  onOpen(
                    occurrence !== undefined
                      ? { occurrence }
                      : item.kind === "task"
                        ? { itemId: item.item_id, view: "tasks" }
                        : { itemId: item.item_id },
                  )
                }
              >
                <span className="planning-sidebar-tile-heading">
                  <small>{timeLabel}</small>
                  <small>{item.kind === "task" ? "任务" : "日程"}</small>
                </span>
                <strong className="planning-sidebar-item-title">
                  {item.title}
                </strong>
                {item.notes_preview ? (
                  <span className="planning-sidebar-note">
                    {item.notes_preview}
                  </span>
                ) : null}
              </button>
            );
          })}
          {financial
            .slice(0, Math.max(0, limit - scheduled.length))
            .map((record) => (
              <button
                type="button"
                className="planning-sidebar-tile is-finance"
                key={record.record_id}
                onClick={() =>
                  onOpen({
                    finance: { kind: "record", entityId: record.record_id },
                  })
                }
              >
                <span className="planning-sidebar-tile-heading">
                  <small>{record.category ?? "收支"}</small>
                  <small>
                    {record.direction === "income" ? "收入" : "支出"}
                  </small>
                </span>
                <strong className="planning-sidebar-item-title">
                  {record.title ||
                    (record.direction === "income" ? "收入" : "支出")}
                </strong>
                <span className="planning-sidebar-note">
                  {record.money.currency} {record.money.amount}
                </span>
              </button>
            ))}
        </div>
        {!calendarPending &&
        calendarError === null &&
        !calendarMore &&
        scheduled.length + financial.length === 0 ? (
          <p className="planning-muted">暂无安排</p>
        ) : null}
        {scheduled.length + financial.length > limit || calendarMore ? (
          <button
            type="button"
            className="planning-text-button"
            onClick={() => onOpen({ date })}
          >
            查看当日全部
          </button>
        ) : null}
      </>
    );
  };
  return (
    <section className="sidebar-surface planning-sidebar" aria-label="计划">
      <header className="planning-section-header">
        <h2>计划</h2>
        <div className="planning-actions">
          <button
            type="button"
            className="planning-icon-button"
            title="刷新"
            aria-label="刷新计划摘要"
            disabled={calendarPending || tasks.pending}
            onClick={() => {
              refreshToday();
              setRefreshIndex((value) => value + 1);
            }}
          >
            <RefreshCw size={15} />
          </button>
          <button
            type="button"
            className="planning-icon-button"
            title="打开计划"
            aria-label="打开计划"
            onClick={() => onOpen({ view: "plans" })}
          >
            <ArrowUpRight size={16} />
          </button>
        </div>
      </header>
      <section className="planning-sidebar-section" aria-label="今日计划">
        <header className="planning-sidebar-section-heading">
          <h3>
            <CalendarDays size={15} aria-hidden="true" />
            今日计划
          </h3>
          <time dateTime={today}>{today.slice(5).replace("-", "/")}</time>
        </header>
        <button
          type="button"
          className="planning-sidebar-day-link"
          onClick={() => onOpen({ date: today })}
        >
          {planningDateTitle(today)}
          <ArrowUpRight size={13} />
        </button>
        {dateRows(today, 6)}
        {calendarPending && calendar.data === null ? (
          <p className="planning-muted" role="status">
            正在读取日程
          </p>
        ) : null}
        {calendarError !== null ? (
          <p className="planning-error" role="alert">
            {planningErrorMessage(calendarError)}
          </p>
        ) : null}
      </section>
      <section className="planning-sidebar-section" aria-label="任务">
        <header className="planning-sidebar-section-heading">
          <h3>
            <ListTodo size={15} aria-hidden="true" />
            任务
          </h3>
          <button
            type="button"
            className="planning-icon-button"
            title="打开任务"
            aria-label="打开任务"
            onClick={() => onOpen({ view: "tasks" })}
          >
            <ArrowUpRight size={15} />
          </button>
        </header>
        <div className="planning-sidebar-tiles">
          {tasks.data?.items.map((item) => {
            const state = progress.get(item.item_id);
            const percent =
              state === undefined || state.total_leaf_tasks === 0
                ? 0
                : Math.round(
                    (100 * state.completed_leaf_tasks) / state.total_leaf_tasks,
                  );
            return (
              <button
                type="button"
                className="planning-sidebar-tile is-task"
                key={item.item_id}
                onClick={() => onOpen({ itemId: item.item_id, view: "tasks" })}
              >
                <span className="planning-sidebar-tile-heading">
                  <strong>{item.title}</strong>
                  <b>{percent}%</b>
                </span>
                <span
                  className="planning-sidebar-progress"
                  role="progressbar"
                  aria-label={`${item.title} 总进度`}
                  aria-valuemin={0}
                  aria-valuemax={100}
                  aria-valuenow={percent}
                >
                  <i style={{ width: `${percent}%` }} />
                </span>
                {item.task_date ? (
                  <time
                    className="planning-sidebar-note"
                    dateTime={item.task_date}
                  >
                    {item.task_date}
                  </time>
                ) : null}
              </button>
            );
          })}
        </div>
        {tasks.data !== null && tasks.data.items.length === 0 ? (
          <p className="planning-muted">暂无任务</p>
        ) : null}
        {tasks.pending && tasks.data === null ? (
          <p className="planning-muted" role="status">
            正在读取任务
          </p>
        ) : null}
        {tasks.error !== null ? (
          <p className="planning-error" role="alert">
            {planningErrorMessage(tasks.error)}
          </p>
        ) : null}
        {tasks.data?.next_cursor != null ? (
          <button
            type="button"
            className="planning-text-button"
            onClick={() => onOpen({ view: "tasks" })}
          >
            查看全部任务
          </button>
        ) : null}
        {children}
      </section>
      <PlanningSidebarFinance
        runtime={runtime}
        today={today}
        timeZone={timeZone}
        refreshIndex={refreshIndex}
        onOpen={onOpen}
      />
      <section className="planning-sidebar-section" aria-label="未来计划">
        <header className="planning-sidebar-section-heading">
          <h3>
            <CalendarDays size={15} aria-hidden="true" />
            未来计划
          </h3>
          <label className="planning-sidebar-horizon">
            <input
              type="number"
              aria-label="未来计划天数"
              min={1}
              max={90}
              value={daysInput}
              onChange={(event) => {
                const value = event.currentTarget.value;
                setDaysInput(value);
                const next = Number(value);
                if (Number.isInteger(next) && next >= 1 && next <= 90) {
                  setDays(next);
                  writePlanningSidebarDays(runtime.preferenceScope, next);
                }
              }}
              onBlur={() => setDaysInput(String(days))}
            />
            天
          </label>
        </header>
        {futureDates.map((date) => (
          <div className="planning-sidebar-future-day" key={date}>
            <button
              type="button"
              className="planning-sidebar-day-link"
              onClick={() => onOpen({ date })}
            >
              {planningDateTitle(date)}
              <ArrowUpRight size={13} />
            </button>
            {dateRows(date, 3)}
          </div>
        ))}
        {calendarMore ? (
          <button
            type="button"
            className="planning-text-button"
            onClick={() =>
              onOpen({ date: addPlanningDays(today, 1), view: "plans" })
            }
          >
            查看未来计划
          </button>
        ) : null}
      </section>
      {pendingOperations}
    </section>
  );
}
