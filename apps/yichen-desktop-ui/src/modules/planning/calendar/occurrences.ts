import type {
  PlanningItemSummary,
  PlanningOccurrence,
  PlanningRecurrenceSeries,
} from "../../../../../../.tmp/yichen-contracts/index.js";
import type { PlanningReadonly } from "../api.js";

export function planningOccurrenceCalendarId(
  value: Pick<PlanningOccurrence, "series_id" | "occurrence_id">,
): string {
  return `occurrence:${value.series_id}:${value.occurrence_id}`;
}
export function planningCalendarProjection(
  items: ReadonlyArray<PlanningReadonly<PlanningItemSummary>>,
  series: ReadonlyArray<PlanningReadonly<PlanningRecurrenceSeries>> | null,
  occurrences: ReadonlyArray<PlanningReadonly<PlanningOccurrence>>,
  showCompleted: boolean,
  kind: "all" | "event" | "task",
): ReadonlyArray<PlanningReadonly<PlanningItemSummary>> {
  const recurring = new Set(series?.map((value) => value.item_id));
  const base = items.filter(
    (item) =>
      (series !== null || item.kind !== "event") &&
      !recurring.has(item.item_id) &&
      (showCompleted || item.task_status !== "completed") &&
      (kind === "all" || item.kind === kind),
  );
  return [
    ...base,
    ...occurrences
      .filter(
        (value) =>
          value.status !== "archived" && value.status !== "deleted" &&
          (showCompleted || value.status === "pending") &&
          (kind === "all" || value.kind === kind),
      )
      .map((value) => ({
        item_id: planningOccurrenceCalendarId(value),
        kind: value.kind,
        title: value.title,
        body_preview: "",
        notes_preview: "",
        schedule: value.schedule,
        task_status: null,
        parent_task_id: null,
        task_date: null,
        task_has_children: false,
        effectively_archived: false,
        completed_at_unix_ms: null,
        archived_at_unix_ms: null,
        updated_at_unix_ms: 0,
        revision: value.revision,
      })),
  ];
}
