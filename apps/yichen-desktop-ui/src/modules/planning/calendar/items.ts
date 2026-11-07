import type {
  PlanningItemSummary,
  PlanningSchedule,
} from "../../../../../../.tmp/yichen-contracts/index.js";
import type { PlanningReadonly } from "../api.js";
import { createPlanningDateFormatter } from "./dates.js";

export type PlanningDayEntry = Readonly<{
  item: PlanningReadonly<PlanningItemSummary>;
  timeLabel: string;
  sortTime: number;
}>;

export function planningEntriesByDate(
  items: ReadonlyArray<PlanningReadonly<PlanningItemSummary>>,
  dates: ReadonlyArray<string>,
  timeZone: string,
): ReadonlyMap<string, ReadonlyArray<PlanningDayEntry>> {
  const format = createPlanningDateFormatter(timeZone);
  const byDate = new Map<string, PlanningDayEntry[]>(
    dates.map((date) => [date, []]),
  );
  for (const item of items) {
    if (item.kind === "task") {
      if (item.task_date !== null && byDate.has(item.task_date))
        byDate.get(item.task_date)?.push({
          item,
          timeLabel: PLANNING_STATUS_LABELS[item.task_status ?? "todo"],
          sortTime: Number.MAX_SAFE_INTEGER,
        });
      continue;
    }
    const schedule = item.schedule;
    const start =
      schedule?.kind === "timed" ? format(schedule.start_unix_ms) : null;
    const end =
      schedule?.kind === "timed" ? format(schedule.end_unix_ms - 1) : null;
    for (const date of dates) {
      const scheduled =
        schedule?.kind === "all_day"
          ? schedule.start_date <= date && date < schedule.end_date
          : start !== null &&
            end !== null &&
            start.date <= date &&
            date <= end.date;
      if (!scheduled) continue;
      let timeLabel = "全天";
      if (scheduled && schedule?.kind === "all_day") timeLabel = "全天";
      if (
        scheduled &&
        schedule?.kind === "timed" &&
        start !== null &&
        end !== null
      ) {
        const finish = format(schedule.end_unix_ms);
        timeLabel =
          start.date === date
            ? finish.date === date
              ? `${start.time} - ${finish.time}`
              : `${start.time} 起`
            : finish.date === date
              ? `至 ${finish.time}`
              : "持续";
      }
      byDate.get(date)?.push({
        item,
        timeLabel,
        sortTime:
          scheduled && schedule?.kind === "timed" ? schedule.start_unix_ms : -1,
      });
    }
  }
  for (const entries of byDate.values()) {
    entries.sort(
      (left, right) =>
        left.sortTime - right.sortTime ||
        left.item.title.localeCompare(right.item.title, "zh-CN") ||
        left.item.item_id.localeCompare(right.item.item_id),
    );
  }
  return byDate;
}

export function planningScheduleLabel(
  schedule: PlanningReadonly<PlanningSchedule> | null,
): string {
  if (schedule === null) return "未安排";
  if (schedule.kind === "all_day") return "全天";
  return createPlanningDateFormatter(schedule.time_zone)(schedule.start_unix_ms)
    .time;
}

export const PLANNING_KIND_LABELS = Object.freeze({
  event: "日程",
  task: "任务",
});
export const PLANNING_STATUS_LABELS = Object.freeze({
  todo: "待办",
  in_progress: "进行中",
  completed: "已完成",
});
