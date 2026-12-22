import { CalendarDays, Check, Circle, Plus, Repeat2 } from "lucide-react";
import { type ReactNode, useEffect, useMemo, useRef, useState } from "react";
import type { PlanningItemSummary } from "../../../../../../.tmp/yichen-contracts/index.js";
import type { PlanningReadonly } from "../api.js";
import {
  type PlanningCalendarView as PlanningCalendarMode,
  type PlanningVisibleRange,
  planningDayLabel,
  planningLunarDateLabel,
} from "./dates.js";
import { type PlanningDayEntry, planningEntriesByDate } from "./items.js";

function CalendarEntry({
  entry,
  onSelect,
  onDrag,
  occurrenceState,
}: Readonly<{
  entry: PlanningDayEntry;
  onSelect: (itemId: string) => void;
  onDrag?: (() => void) | undefined;
  occurrenceState?: "pending" | "skipped" | "archived" | "deleted" | undefined;
}>) {
  const complete =
    entry.item.task_status === "completed" || occurrenceState === "skipped";
  return (
    <button
      type="button"
      className={`planning-calendar-entry planning-calendar-entry--${entry.item.kind}${complete ? " is-complete" : ""}${occurrenceState === "skipped" ? " is-skipped" : ""}`}
      onClick={() => onSelect(entry.item.item_id)}
      title={entry.item.title}
      draggable={onDrag !== undefined && !complete}
      onDragStart={(event) => {
        if (onDrag === undefined || complete) {
          event.preventDefault();
          return;
        }
        event.dataTransfer.effectAllowed = "move";
        event.dataTransfer.setData("text/plain", "planning-schedule");
        onDrag();
      }}
    >
      <span className="planning-entry-heading">
        {entry.item.kind === "task" ? (
          complete ? (
            <Check aria-hidden="true" size={14} />
          ) : (
            <Circle aria-hidden="true" size={14} />
          )
        ) : (
          <CalendarDays aria-hidden="true" size={14} />
        )}
        <span className="planning-entry-title">{entry.item.title}</span>
      </span>
      <span className="planning-entry-meta">
        <span>{entry.timeLabel}</span>
        {occurrenceState !== undefined ? (
          <span>
            <Repeat2 size={11} aria-hidden="true" />
            {occurrenceState === "skipped" ? "已跳过" : "本次"}
          </span>
        ) : null}
      </span>
    </button>
  );
}

export type PlanningCalendarMoveRequest = Readonly<{
  itemId: string;
  revision: number;
  fromDate: string;
  toDate: string;
  isOccurrence: boolean;
}>;

export function PlanningCalendarView({
  range,
  view,
  anchor,
  today,
  timeZone,
  items,
  selectedDate,
  onSelectDate,
  onSelectItem,
  onCreate,
  onReschedule,
  occurrenceStates,
  dayFooter,
}: Readonly<{
  range: PlanningVisibleRange;
  view: PlanningCalendarMode;
  anchor: string;
  today: string;
  timeZone: string;
  items: ReadonlyArray<PlanningReadonly<PlanningItemSummary>>;
  selectedDate: string;
  onSelectDate: (date: string) => void;
  onSelectItem: (itemId: string) => void;
  onCreate: (date: string) => void;
  onReschedule?: ((request: PlanningCalendarMoveRequest) => void) | undefined;
  occurrenceStates?: ReadonlyMap<string, "pending" | "skipped" | "archived" | "deleted">;
  dayFooter?: (date: string) => ReactNode;
}>) {
  const dragged = useRef<Omit<PlanningCalendarMoveRequest, "toDate"> | null>(null);
  const [dropDate, setDropDate] = useState<string | null>(null);
  const calendarElement = useRef<HTMLElement>(null);
  const dragActive = useRef(false);
  const byDate = useMemo(
    () => planningEntriesByDate(items, range.dates, timeZone),
    [items, range.dates, timeZone],
  );
  useEffect(() => {
    const calendar = calendarElement.current;
    if (view !== "month" || calendar === null) return;
    const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)");
    const directions = new WeakMap<HTMLElement, number>();
    const manualUntil = new WeakMap<HTMLElement, number>();
    const automaticAt = new WeakMap<HTMLElement, number>();
    let timer: ReturnType<typeof setInterval> | undefined;
    const manual = (event: Event) => {
      if (!(event.target instanceof Element)) return;
      const entries = event.target.closest<HTMLElement>(
        ".planning-calendar-entries",
      );
      if (
        entries !== null &&
        Date.now() - (automaticAt.get(entries) ?? 0) > 1200
      )
        manualUntil.set(entries, Date.now() + 20_000);
    };
    const tick = () => {
      if (dragActive.current || document.hidden || reducedMotion.matches)
        return;
      for (const entries of calendar.querySelectorAll<HTMLElement>(
        ".planning-calendar-entries",
      )) {
        const maximum = entries.scrollHeight - entries.clientHeight;
        const box = entries.getBoundingClientRect();
        if (
          maximum <= 2 ||
          box.bottom <= 0 ||
          box.top >= window.innerHeight ||
          entries
            .closest(".planning-calendar-day")
            ?.matches(":hover, :focus-within") ||
          (manualUntil.get(entries) ?? 0) > Date.now()
        )
          continue;
        let direction = directions.get(entries) ?? 1;
        if (entries.scrollTop >= maximum - 2) direction = -1;
        if (entries.scrollTop <= 2) direction = 1;
        directions.set(entries, direction);
        automaticAt.set(entries, Date.now());
        entries.scrollTo({
          top: Math.max(
            0,
            Math.min(
              maximum,
              entries.scrollTop + direction * entries.clientHeight * 0.75,
            ),
          ),
          behavior: "smooth",
        });
      }
    };
    const schedule = () => {
      if (timer !== undefined) clearInterval(timer);
      timer =
        !document.hidden && !reducedMotion.matches
          ? setInterval(tick, 6000)
          : undefined;
    };
    calendar.addEventListener("wheel", manual, {
      passive: true,
      capture: true,
    });
    calendar.addEventListener("pointerdown", manual, true);
    calendar.addEventListener("scroll", manual, true);
    document.addEventListener("visibilitychange", schedule);
    reducedMotion.addEventListener("change", schedule);
    schedule();
    return () => {
      if (timer !== undefined) clearInterval(timer);
      calendar.removeEventListener("wheel", manual, true);
      calendar.removeEventListener("pointerdown", manual, true);
      calendar.removeEventListener("scroll", manual, true);
      document.removeEventListener("visibilitychange", schedule);
      reducedMotion.removeEventListener("change", schedule);
    };
  }, [view]);
  return (
    <section
      ref={calendarElement}
      className={`planning-calendar planning-calendar--${view}`}
      aria-label={
        view === "month" ? "月日历" : view === "week" ? "周日历" : "日历"
      }
    >
      {view === "month" ? (
        <div className="planning-month-weekdays" aria-hidden="true">
          {range.dates.slice(0, 7).map((date) => (
            <span key={date}>{planningDayLabel(date).weekday}</span>
          ))}
        </div>
      ) : null}
      {range.dates.map((date) => {
        const label = planningDayLabel(date);
        const lunar = planningLunarDateLabel(date);
        const entries = byDate.get(date) ?? [];
        const gregorian = date.replaceAll("-", "/");
        const fullDate = `${gregorian} ${label.weekday}`;
        const hasEvent = entries.some((entry) => entry.item.kind === "event");
        const dayLabel = `${fullDate}${lunar === null ? "" : ` · ${lunar}`}${hasEvent ? " · 有日程" : ""}`;
        return (
          <section
            key={date}
            className={`planning-calendar-day${date === today ? " is-today" : ""}${date === selectedDate ? " is-selected" : ""}${dropDate === date ? " is-drop-target" : ""}${view === "month" && date.slice(0, 7) !== anchor.slice(0, 7) ? " is-outside" : ""}`}
            aria-label={date}
            onDragOver={(event) => {
              if (dragged.current === null || onReschedule === undefined)
                return;
              event.preventDefault();
              event.dataTransfer.dropEffect = "move";
              setDropDate(date);
            }}
            onDrop={(event) => {
              const value = dragged.current;
              dragged.current = null;
              setDropDate(null);
              if (value === null || onReschedule === undefined) return;
              event.preventDefault();
              if (value.fromDate !== date)
                onReschedule({ ...value, toDate: date });
            }}
            onDragEnd={() => {
              dragActive.current = false;
              dragged.current = null;
              setDropDate(null);
            }}
          >
            <header>
              <button
                type="button"
                className="planning-day-heading"
                aria-label={dayLabel}
                aria-current={date === today ? "date" : undefined}
                aria-pressed={date === selectedDate}
                title={dayLabel}
                onFocus={(event) => {
                  if (view === "month" && event.currentTarget.matches(":focus-visible")) {
                    event.currentTarget.closest("header")?.scrollIntoView({ block: "nearest", inline: "nearest" });
                  }
                }}
                onClick={() => onSelectDate(date)}
              >
                <strong className="planning-day-gregorian">
                  {view === "month" ? (
                    <>
                      <span className="planning-day-number">{label.day}</span>
                      <span className="planning-day-focus-weekday">{label.weekday}</span>
                    </>
                  ) : fullDate}
                </strong>
              </button>
              <button
                type="button"
                className="planning-icon-button planning-day-add"
                onClick={() => onCreate(date)}
                aria-label={`${date} 新建`}
                title="新建"
              >
                <Plus size={16} aria-hidden="true" />
              </button>
              <div className="planning-day-context" aria-hidden="true">
                {lunar !== null ? <span className="planning-day-lunar">{lunar}</span> : null}
                {hasEvent ? <span className="planning-day-event-mark" /> : null}
                {view === "month" ? <span className="planning-day-full-date">{gregorian}</span> : null}
              </div>
            </header>
            <div className="planning-calendar-entries">
              {entries.map((entry) => (
                <CalendarEntry
                  key={entry.item.item_id}
                  entry={entry}
                  onSelect={onSelectItem}
                  occurrenceState={occurrenceStates?.get(entry.item.item_id)}
                  onDrag={
                    onReschedule === undefined
                      ? undefined
                      : () => {
                          dragActive.current = true;
                          dragged.current = {
                            itemId: entry.item.item_id,
                            revision: entry.item.revision,
                            fromDate: date,
                            isOccurrence: occurrenceStates?.has(entry.item.item_id) ?? false,
                          };
                        }
                  }
                />
              ))}
              {entries.length === 0 && view !== "month" ? (
                <span className="planning-calendar-empty">无日程</span>
              ) : null}
            </div>
            {dayFooter?.(date)}
          </section>
        );
      })}
    </section>
  );
}
