import { CalendarDays, ChevronRight, Pencil, Plus } from "lucide-react";
import { useMemo, useState } from "react";
import type { PlanningItemSummary } from "../../../../../.tmp/yichen-contracts/index.js";
import type { PlanningReadonly, PlanningRuntimePort } from "./api.js";
import {
  type PlanningVisibleRange,
  planningDayLabel,
} from "./calendar/dates.js";
import {
  type PlanningDayEntry,
  planningEntriesByDate,
} from "./calendar/items.js";
import { planningErrorMessage } from "./errors.js";
import { usePlanningQuery } from "./use-planning-query.js";

function PlanningAgendaEntry({
  runtime,
  entry,
  itemId,
  onEdit,
}: Readonly<{
  runtime: PlanningRuntimePort;
  entry: PlanningDayEntry;
  itemId: string;
  onEdit: () => void;
}>) {
  const [open, setOpen] = useState(false);
  const detail = usePlanningQuery(
    runtime,
    `agenda:item:${itemId}`,
    () => runtime.get({ item_id: itemId }),
    open,
  );
  return (
    <li
      className={`planning-agenda-entry planning-agenda-entry--${entry.item.kind}`}
    >
      <div className="planning-agenda-row">
        <button
          type="button"
          className="planning-agenda-title"
          aria-expanded={open}
          onClick={() => setOpen((value) => !value)}
        >
          <ChevronRight size={14} className={open ? "is-expanded" : ""} />
          <CalendarDays size={15} />
          <strong>{entry.item.title}</strong>
          <span>{entry.timeLabel}</span>
        </button>
        <button
          type="button"
          className="planning-icon-button"
          title="编辑"
          aria-label={`${entry.item.title} 编辑`}
          onClick={onEdit}
        >
          <Pencil size={15} />
        </button>
      </div>
      {open ? (
        <div className="planning-agenda-detail">
          {detail.error !== null ? (
            <p className="planning-error" role="alert">
              {planningErrorMessage(detail.error)}{" "}
              <button
                type="button"
                className="planning-text-button"
                onClick={detail.refresh}
              >
                重试
              </button>
            </p>
          ) : detail.data === null ? (
            <p className="planning-muted">正在读取</p>
          ) : (
            <p>{detail.data.item.notes || "无备注"}</p>
          )}
        </div>
      ) : null}
    </li>
  );
}

export function PlanningAgendaView({
  runtime,
  range,
  timeZone,
  items,
  onSelect,
  onCreate,
  resolveItemId,
  contentResolved,
}: Readonly<{
  runtime: PlanningRuntimePort;
  range: PlanningVisibleRange;
  timeZone: string;
  items: ReadonlyArray<PlanningReadonly<PlanningItemSummary>>;
  onSelect: (itemId: string) => void;
  onCreate: (date: string) => void;
  resolveItemId: (itemId: string) => string;
  contentResolved: boolean;
}>) {
  const entries = useMemo(
    () =>
      planningEntriesByDate(
        items.filter((item) => item.kind === "event"),
        range.dates,
        timeZone,
      ),
    [items, range.dates, timeZone],
  );
  const contentDates = range.dates.filter(
    (date) => (entries.get(date)?.length ?? 0) > 0,
  );
  return (
    <section className="planning-agenda" aria-label="日期计划">
      {contentDates.map((date) => {
        const label = planningDayLabel(date);
        return (
          <section
            key={date}
            className="planning-agenda-day"
            aria-label={`${date} 计划`}
          >
            <header>
              <h2>
                {label.date} <span>{label.weekday}</span>
              </h2>
              <button
                type="button"
                className="planning-icon-button"
                title="新建日程"
                aria-label={`${date} 新建日程`}
                onClick={() => onCreate(date)}
              >
                <Plus size={15} />
              </button>
            </header>
            <ul>
              {entries.get(date)?.map((entry) => (
                <PlanningAgendaEntry
                  key={entry.item.item_id}
                  runtime={runtime}
                  entry={entry}
                  itemId={resolveItemId(entry.item.item_id)}
                  onEdit={() => onSelect(entry.item.item_id)}
                />
              ))}
            </ul>
          </section>
        );
      })}
      {contentResolved && contentDates.length === 0 ? (
        <p className="planning-empty">暂无安排</p>
      ) : null}
    </section>
  );
}
