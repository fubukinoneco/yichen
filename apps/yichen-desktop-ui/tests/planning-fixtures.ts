import type {
  PlanningItem,
  PlanningItemSummary,
  PlanningMutationAction,
  PlanningMutationResult,
} from "../../../.tmp/yichen-contracts/index.js";

export function planningTestItem(
  overrides: Partial<PlanningItem> = {},
): PlanningItem {
  return {
    item_id: "item-1",
    kind: "task",
    title: "Task",
    body: "Full task content",
    notes: "Full notes",
    schedule: null,
    task_status: "todo",
    parent_task_id: null,
    task_date: null,
    task_has_children: false,
    effectively_archived: false,
    completed_at_unix_ms: null,
    archived_at_unix_ms: null,
    created_at_unix_ms: 1000,
    updated_at_unix_ms: 1000,
    revision: 1,
    ...overrides,
  };
}

export function planningTestSummary(
  overrides: Partial<PlanningItem> = {},
): PlanningItemSummary {
  const item = planningTestItem(overrides);
  return {
    item_id: item.item_id,
    kind: item.kind,
    title: item.title,
    body_preview: item.body.slice(0, 160),
    notes_preview: item.notes.slice(0, 160),
    schedule: item.schedule,
    task_status: item.task_status,
    parent_task_id: item.parent_task_id,
    task_date: item.task_date,
    task_has_children: item.task_has_children,
    effectively_archived: item.effectively_archived,
    completed_at_unix_ms: item.completed_at_unix_ms,
    archived_at_unix_ms: item.archived_at_unix_ms,
    updated_at_unix_ms: item.updated_at_unix_ms,
    revision: item.revision,
  };
}

export function planningTestMutation(
  mutationId: string,
  cursor = 1,
  action: PlanningMutationAction = "task_create",
): PlanningMutationResult {
  return {
    receipt: {
      mutation_id: mutationId,
      action,
      item: planningTestItem(),
      change_cursor: cursor,
      committed_at_unix_ms: 1000,
    },
    replayed: false,
  };
}

export function planningDeferred<Result>(): Readonly<{
  promise: Promise<Result>;
  resolve: (result: Result) => void;
  reject: (error: unknown) => void;
}> {
  let resolve: ((result: Result) => void) | undefined;
  let reject: ((error: unknown) => void) | undefined;
  const promise = new Promise<Result>((yes, no) => {
    resolve = yes;
    reject = no;
  });
  return {
    promise,
    resolve: (result) => {
      if (resolve === undefined) throw new Error("Deferred is not initialized");
      resolve(result);
    },
    reject: (error) => {
      if (reject === undefined) throw new Error("Deferred is not initialized");
      reject(error);
    },
  };
}
