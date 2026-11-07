import type {
  PlanningItem,
  PlanningMutationAction,
  PlanningMutationResult,
} from "../../../../../.tmp/yichen-contracts/index.js";
import {
  createPlanningMutationId,
  type PlanningReadonly,
  type PlanningRuntimePort,
  planningPrecondition,
} from "./api.js";
import { addPlanningDays } from "./calendar/dates.js";
import { type PlanningDraft, planningScheduleFromDraft } from "./draft.js";
import { planningInputError } from "./errors.js";

export type PlanningSubmission = Readonly<{
  mutationId: string;
  action: PlanningMutationAction;
  send: () => Promise<PlanningReadonly<PlanningMutationResult>>;
}>;

export async function preparePlanningSubmission(
  runtime: PlanningRuntimePort,
  draft: PlanningDraft,
  original: PlanningReadonly<PlanningItem> | null,
): Promise<PlanningSubmission> {
  if (draft.title.trim() === "")
    throw planningInputError("planning.title_required");
  if (original?.effectively_archived)
    throw planningInputError("planning.item_archived");
  if (draft.kind === "task" && draft.taskDate !== "")
    addPlanningDays(draft.taskDate, 0);
  const schedule = await planningScheduleFromDraft(runtime, draft, original);
  const mutationId = createPlanningMutationId();
  const base = {
    mutation_id: mutationId,
    title: draft.title.trim(),
    notes: draft.notes,
  };
  if (draft.kind === "event") {
    if (schedule === null) throw planningInputError("planning.request_invalid");
    if (original === null) {
      const request = { ...base, schedule };
      return {
        mutationId,
        action: "event_create",
        send: () => runtime.eventCreate(request),
      };
    }
    const request = {
      ...base,
      schedule,
      precondition: planningPrecondition(original),
    };
    return {
      mutationId,
      action: "event_update",
      send: () => runtime.eventUpdate(request),
    };
  }
  const task = {
    ...base,
    body: draft.body,
    parent_task_id: draft.parentTaskId || null,
    task_date: draft.taskDate || null,
  };
  if (original === null)
    return {
      mutationId,
      action: "task_create",
      send: () => runtime.taskCreate(task),
    };
  const request = { ...task, precondition: planningPrecondition(original) };
  return {
    mutationId,
    action: "task_update",
    send: () => runtime.taskUpdate(request),
  };
}

export function preparePlanningItemAction(
  runtime: PlanningRuntimePort,
  item: PlanningReadonly<PlanningItem>,
  action: "complete" | "archive" | "restore" | "reopen" | "delete",
): PlanningSubmission {
  const mutationId = createPlanningMutationId();
  const request = {
    mutation_id: mutationId,
    precondition: planningPrecondition(item),
  };
  if (action === "complete" || action === "reopen")
    if (
      item.kind !== "task" ||
      item.task_has_children ||
      item.effectively_archived
    )
      throw planningInputError("planning.task_not_leaf");
  if (action === "complete" || action === "reopen")
    return {
      mutationId,
      action: "task_complete",
      send: () =>
        runtime.taskComplete({ ...request, completed: action === "complete" }),
    };
  if (action === "archive")
    return {
      mutationId,
      action: "item_archive",
      send: () => runtime.archive(request),
    };
  if (action === "delete") return { mutationId, action: "item_delete", send: () => runtime.itemDelete(request) };
  return {
    mutationId,
    action: "item_restore",
    send: () => runtime.restore(request),
  };
}
