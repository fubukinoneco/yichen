import type {
  PlanningItem,
  PlanningSchedule,
} from "../../../../../../.tmp/yichen-contracts/index.js";
import type { PlanningReadonly, PlanningRuntimePort } from "../api.js";
import { planningDraftFromItem, planningScheduleFromDraft } from "../draft.js";
import { planningInputError } from "../errors.js";
import { addPlanningDays, planningDaysBetween } from "./dates.js";

export async function shiftPlanningSchedule(
  runtime: PlanningRuntimePort,
  item: PlanningReadonly<PlanningItem>,
  fromDate: string,
  toDate: string,
  timeZone: string,
): Promise<PlanningSchedule> {
  if (item.schedule === null)
    throw planningInputError("planning.schedule_required");
  const offset = planningDaysBetween(fromDate, toDate);
  const original = planningDraftFromItem(item, fromDate, timeZone);
  const schedule = await planningScheduleFromDraft(
    runtime,
    {
      ...original,
      startDate: addPlanningDays(original.startDate, offset),
      endDate: addPlanningDays(original.endDate, offset),
      startChoiceMs: null,
      endChoiceMs: null,
    },
    item,
  );
  if (schedule === null) throw planningInputError("planning.schedule_required");
  return schedule;
}
