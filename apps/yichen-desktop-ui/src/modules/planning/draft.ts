import type {
  PlanningItem,
  PlanningItemKind,
  PlanningSchedule,
} from "../../../../../.tmp/yichen-contracts/index.js";
import type { PlanningReadonly, PlanningRuntimePort } from "./api.js";
import {
  addPlanningDays,
  createPlanningDateFormatter,
} from "./calendar/dates.js";
import { planningInputError } from "./errors.js";

export type PlanningDraft = Readonly<{
  kind: PlanningItemKind;
  title: string;
  body: string;
  notes: string;
  scheduleMode: "none" | "all_day" | "timed";
  startDate: string;
  endDate: string;
  startTime: string;
  endTime: string;
  timeZone: string;
  parentTaskId: string;
  taskDate: string;
  startChoiceMs: number | null;
  endChoiceMs: number | null;
}>;

export function createPlanningDraft(
  kind: PlanningItemKind,
  date: string,
  timeZone: string,
): PlanningDraft {
  return {
    kind,
    title: "",
    body: "",
    notes: "",
    scheduleMode: kind === "event" ? "all_day" : "none",
    startDate: date,
    endDate: date,
    startTime: "09:00",
    endTime: "10:00",
    timeZone,
    parentTaskId: "",
    taskDate: "",
    startChoiceMs: null,
    endChoiceMs: null,
  };
}

export function planningDraftFromItem(
  item: PlanningReadonly<PlanningItem>,
  date: string,
  timeZone: string,
): PlanningDraft {
  const draft = createPlanningDraft(item.kind, date, timeZone);
  const schedule = item.schedule;
  const start =
    schedule?.kind === "timed"
      ? createPlanningDateFormatter(schedule.time_zone)(schedule.start_unix_ms)
      : null;
  const end =
    schedule?.kind === "timed"
      ? createPlanningDateFormatter(schedule.time_zone)(schedule.end_unix_ms)
      : null;
  return {
    ...draft,
    title: item.title,
    body: item.body,
    notes: item.notes,
    scheduleMode: schedule?.kind ?? "none",
    startDate:
      schedule?.kind === "all_day"
        ? schedule.start_date
        : (start?.date ?? date),
    endDate:
      schedule?.kind === "all_day"
        ? addPlanningDays(schedule.end_date, -1)
        : (end?.date ?? date),
    startTime: start?.time ?? draft.startTime,
    endTime: end?.time ?? draft.endTime,
    timeZone: schedule?.kind === "timed" ? schedule.time_zone : timeZone,
    parentTaskId: item.parent_task_id ?? "",
    taskDate: item.task_date ?? "",
  };
}

export type PlanningTimeChoice = Readonly<{
  unix_ms: number;
  offset_seconds: number;
}>;

export class PlanningTimeResolutionRequired extends Error {
  readonly code = "planning.time_ambiguous";
  constructor(
    readonly field: "start" | "end",
    readonly candidates: ReadonlyArray<PlanningTimeChoice>,
  ) {
    super("Choose an explicit instant for this local time");
    this.name = "PlanningTimeResolutionRequired";
  }
}

async function resolveTime(
  runtime: PlanningRuntimePort,
  draft: PlanningDraft,
  field: "start" | "end",
): Promise<number> {
  const resolution = await runtime.resolveLocalTime({
    local_date_time: `${field === "start" ? draft.startDate : draft.endDate}T${field === "start" ? draft.startTime : draft.endTime}`,
    time_zone: draft.timeZone,
  });
  if (resolution.status === "nonexistent")
    throw planningInputError("planning.time_nonexistent");
  if (resolution.status === "unique") return resolution.candidate.unix_ms;
  const selected = field === "start" ? draft.startChoiceMs : draft.endChoiceMs;
  if (
    selected !== null &&
    resolution.candidates.some((candidate) => candidate.unix_ms === selected)
  )
    return selected;
  throw new PlanningTimeResolutionRequired(field, resolution.candidates);
}

function sameScheduleInputs(
  left: PlanningDraft,
  right: PlanningDraft,
): boolean {
  return (
    left.scheduleMode === right.scheduleMode &&
    left.startDate === right.startDate &&
    left.endDate === right.endDate &&
    left.startTime === right.startTime &&
    left.endTime === right.endTime &&
    left.timeZone === right.timeZone
  );
}

export async function planningScheduleFromDraft(
  runtime: PlanningRuntimePort,
  draft: PlanningDraft,
  originalItem: PlanningReadonly<PlanningItem> | null,
): Promise<PlanningSchedule | null> {
  if (draft.kind !== "event" || draft.scheduleMode === "none") return null;
  if (
    originalItem !== null &&
    sameScheduleInputs(
      draft,
      planningDraftFromItem(originalItem, draft.startDate, draft.timeZone),
    )
  ) {
    return originalItem.schedule === null ? null : { ...originalItem.schedule };
  }
  if (draft.scheduleMode === "all_day") {
    const endDate = addPlanningDays(draft.endDate, 1);
    if (draft.startDate >= endDate)
      throw planningInputError("planning.duration_invalid");
    addPlanningDays(draft.startDate, 0);
    return { kind: "all_day", start_date: draft.startDate, end_date: endDate };
  }
  const start = await resolveTime(runtime, draft, "start");
  const end = await resolveTime(runtime, draft, "end");
  if (end <= start) throw planningInputError("planning.duration_invalid");
  return {
    kind: "timed",
    start_unix_ms: start,
    end_unix_ms: end,
    time_zone: draft.timeZone,
  };
}

export function planningOffsetLabel(offsetSeconds: number): string {
  const absolute = Math.abs(offsetSeconds);
  return `UTC${offsetSeconds < 0 ? "-" : "+"}${String(Math.floor(absolute / 3600)).padStart(2, "0")}:${String(Math.floor((absolute % 3600) / 60)).padStart(2, "0")}`;
}
