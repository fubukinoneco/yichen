import type * as Contracts from "../../../../../.tmp/yichen-contracts/index.js";
import type {
  PlanningArchiveRequest,
  PlanningCalendarListRequest,
  PlanningEventCreateRequest,
  PlanningEventUpdateRequest,
  PlanningInspectRequest,
  PlanningInspectResult,
  PlanningItem,
  PlanningItemGetRequest,
  PlanningItemGetResult,
  PlanningItemsListRequest,
  PlanningListResult,
  PlanningLocalTimeResolveRequest,
  PlanningLocalTimeResolveResult,
  PlanningMutationResult,
  PlanningOperationGetRequest,
  PlanningOperationGetResult,
  PlanningRestoreRequest,
  PlanningTaskCompleteRequest,
  PlanningTaskCreateRequest,
  PlanningTaskUpdateRequest,
  RevisionedWritePrecondition,
} from "../../../../../.tmp/yichen-contracts/index.js";
import { clearPlanningOperations } from "./pending-operations.js";
import { clearPlanningResourceOperations } from "./resource-operations.js";

export type PlanningReadonly<T> =
  T extends ReadonlyArray<infer Item>
    ? ReadonlyArray<PlanningReadonly<Item>>
    : T extends object
      ? { readonly [Key in keyof T]: PlanningReadonly<T[Key]> }
      : T;

export type PlanningChange = Readonly<{
  scopeKey: string;
  changeCursor: number;
}>;

export interface PlanningRuntimePort {
  readonly scopeKey: string;
  readonly preferenceScope: string;
  inspect(
    request: PlanningInspectRequest,
  ): Promise<PlanningReadonly<PlanningInspectResult>>;
  calendarList(
    request: PlanningCalendarListRequest,
  ): Promise<PlanningReadonly<PlanningListResult>>;
  itemsList(
    request: PlanningItemsListRequest,
  ): Promise<PlanningReadonly<PlanningListResult>>;
  get(
    request: PlanningItemGetRequest,
  ): Promise<PlanningReadonly<PlanningItemGetResult>>;
  taskTreeGet(request: Contracts.PlanningTaskTreeGetRequest): Promise<PlanningReadonly<Contracts.PlanningTaskTreeGetResult>>;
  itemDelete(request: Contracts.PlanningItemDeleteRequest): Promise<PlanningReadonly<PlanningMutationResult>>;
  operationGet(
    request: PlanningOperationGetRequest,
  ): Promise<PlanningReadonly<PlanningOperationGetResult>>;
  resolveLocalTime(
    request: PlanningLocalTimeResolveRequest,
  ): Promise<PlanningReadonly<PlanningLocalTimeResolveResult>>;
  eventCreate(
    request: PlanningEventCreateRequest,
  ): Promise<PlanningReadonly<PlanningMutationResult>>;
  eventUpdate(
    request: PlanningEventUpdateRequest,
  ): Promise<PlanningReadonly<PlanningMutationResult>>;
  taskCreate(
    request: PlanningTaskCreateRequest,
  ): Promise<PlanningReadonly<PlanningMutationResult>>;
  taskUpdate(
    request: PlanningTaskUpdateRequest,
  ): Promise<PlanningReadonly<PlanningMutationResult>>;
  taskComplete(
    request: PlanningTaskCompleteRequest,
  ): Promise<PlanningReadonly<PlanningMutationResult>>;
  archive(
    request: PlanningArchiveRequest,
  ): Promise<PlanningReadonly<PlanningMutationResult>>;
  restore(
    request: PlanningRestoreRequest,
  ): Promise<PlanningReadonly<PlanningMutationResult>>;
  recurrenceList(
    request: Contracts.PlanningRecurrenceListRequest,
  ): Promise<PlanningReadonly<Contracts.PlanningRecurrenceListResult>>;
  recurrencePreview(
    request: Contracts.PlanningRecurrencePreviewRequest,
  ): Promise<PlanningReadonly<Contracts.PlanningRecurrencePreviewResult>>;
  recurrenceSet(
    request: Contracts.PlanningRecurrenceSetRequest,
  ): Promise<PlanningReadonly<Contracts.PlanningScheduleMutationResult>>;
  recurrenceState(
    request: Contracts.PlanningRecurrenceStateRequest,
  ): Promise<PlanningReadonly<Contracts.PlanningScheduleMutationResult>>;
  occurrenceChange(
    request: Contracts.PlanningOccurrenceChangeRequest,
  ): Promise<PlanningReadonly<Contracts.PlanningScheduleMutationResult>>;
  scheduleOperationGet(
    request: PlanningOperationGetRequest,
  ): Promise<PlanningReadonly<Contracts.PlanningScheduleOperationGetResult>>;
  financeSettingsGet(
    request: Record<string, never>,
  ): Promise<PlanningReadonly<Contracts.PlanningFinanceSettingsResult>>;
  financeSettingsUpdate(
    request: Contracts.PlanningFinanceSettingsUpdateRequest,
  ): Promise<PlanningReadonly<Contracts.PlanningFinanceMutationResult>>;
  financeRecordCreate(
    request: Contracts.PlanningFinanceRecordCreateRequest,
  ): Promise<PlanningReadonly<Contracts.PlanningFinanceMutationResult>>;
  financeRecordUpdate(
    request: Contracts.PlanningFinanceRecordUpdateRequest,
  ): Promise<PlanningReadonly<Contracts.PlanningFinanceMutationResult>>;
  financeRecordsList(
    request: Contracts.PlanningFinanceRecordsListRequest,
  ): Promise<PlanningReadonly<Contracts.PlanningFinanceRecordsListResult>>;
  financeGet(
    request: Contracts.PlanningFinanceGetRequest,
  ): Promise<PlanningReadonly<Contracts.PlanningFinanceGetResult>>;
  financeArchive(
    request: Contracts.PlanningFinanceArchiveRequest,
  ): Promise<PlanningReadonly<Contracts.PlanningFinanceMutationResult>>;
  financeRestore(
    request: Contracts.PlanningFinanceRestoreRequest,
  ): Promise<PlanningReadonly<Contracts.PlanningFinanceMutationResult>>;
  financeBudgetCreate(
    request: Contracts.PlanningBudgetCreateRequest,
  ): Promise<PlanningReadonly<Contracts.PlanningFinanceMutationResult>>;
  financeBudgetUpdate(
    request: Contracts.PlanningBudgetUpdateRequest,
  ): Promise<PlanningReadonly<Contracts.PlanningFinanceMutationResult>>;
  financeBudgetsList(
    request: Contracts.PlanningBudgetsListRequest,
  ): Promise<PlanningReadonly<Contracts.PlanningBudgetsListResult>>;
  financeProjection(request: Contracts.PlanningFinanceProjectionRequest): Promise<PlanningReadonly<Contracts.PlanningFinanceProjectionResult>>;
  financeCategories(request: Contracts.PlanningFinanceCategoriesRequest): Promise<PlanningReadonly<Contracts.PlanningFinanceCategoriesResult>>;
  financeStatistics(
    request: Contracts.PlanningFinanceStatisticsRequest,
  ): Promise<PlanningReadonly<Contracts.PlanningFinanceStatisticsResult>>;
  financeOperationGet(
    request: PlanningOperationGetRequest,
  ): Promise<PlanningReadonly<Contracts.PlanningFinanceOperationGetResult>>;
  subscribeChanged(listener: (change: PlanningChange) => void): () => void;
  dispose(): void;
}

export type PlanningCommandInvoker = <Request, Response>(
  tauriCommand: string,
  protocolCommand: string,
  payload: Request,
) => Promise<Response>;

type PlanningCommand = Readonly<{ tauri: string; protocol: string }>;

export const PLANNING_COMMANDS = freezeResult({
  inspect: { tauri: "planning_inspect", protocol: "planning.inspect" },
  calendarList: {
    tauri: "planning_calendar_list",
    protocol: "planning.calendar.list",
  },
  itemsList: { tauri: "planning_items_list", protocol: "planning.items.list" },
  get: { tauri: "planning_item_get", protocol: "planning.item.get" },
  taskTreeGet: { tauri: "planning_task_tree_get", protocol: "planning.task.tree.get" },
  itemDelete: { tauri: "planning_item_delete", protocol: "planning.item.delete" },
  operationGet: {
    tauri: "planning_operation_get",
    protocol: "planning.operation.get",
  },
  resolveLocalTime: {
    tauri: "planning_local_time_resolve",
    protocol: "planning.local_time.resolve",
  },
  eventCreate: {
    tauri: "planning_event_create",
    protocol: "planning.event.create",
  },
  eventUpdate: {
    tauri: "planning_event_update",
    protocol: "planning.event.update",
  },
  taskCreate: {
    tauri: "planning_task_create",
    protocol: "planning.task.create",
  },
  taskUpdate: {
    tauri: "planning_task_update",
    protocol: "planning.task.update",
  },
  taskComplete: {
    tauri: "planning_task_complete",
    protocol: "planning.task.complete",
  },
  archive: { tauri: "planning_archive", protocol: "planning.archive" },
  restore: { tauri: "planning_restore", protocol: "planning.restore" },
  recurrenceList: {
    tauri: "planning_recurrence_list",
    protocol: "planning.recurrence.list",
  },
  recurrencePreview: {
    tauri: "planning_recurrence_preview",
    protocol: "planning.recurrence.preview",
  },
  recurrenceSet: {
    tauri: "planning_recurrence_set",
    protocol: "planning.recurrence.set",
  },
  recurrenceState: {
    tauri: "planning_recurrence_state",
    protocol: "planning.recurrence.state",
  },
  occurrenceChange: {
    tauri: "planning_occurrence_change",
    protocol: "planning.occurrence.change",
  },
  scheduleOperationGet: {
    tauri: "planning_schedule_operation_get",
    protocol: "planning.schedule.operation.get",
  },
  financeSettingsGet: {
    tauri: "planning_finance_settings_get",
    protocol: "planning.finance.settings.get",
  },
  financeSettingsUpdate: {
    tauri: "planning_finance_settings_update",
    protocol: "planning.finance.settings.update",
  },
  financeRecordCreate: {
    tauri: "planning_finance_record_create",
    protocol: "planning.finance.record.create",
  },
  financeRecordUpdate: {
    tauri: "planning_finance_record_update",
    protocol: "planning.finance.record.update",
  },
  financeRecordsList: {
    tauri: "planning_finance_records_list",
    protocol: "planning.finance.records.list",
  },
  financeGet: {
    tauri: "planning_finance_get",
    protocol: "planning.finance.get",
  },
  financeArchive: {
    tauri: "planning_finance_archive",
    protocol: "planning.finance.archive",
  },
  financeRestore: {
    tauri: "planning_finance_restore",
    protocol: "planning.finance.restore",
  },
  financeBudgetCreate: {
    tauri: "planning_finance_budget_create",
    protocol: "planning.finance.budget.create",
  },
  financeBudgetUpdate: {
    tauri: "planning_finance_budget_update",
    protocol: "planning.finance.budget.update",
  },
  financeBudgetsList: {
    tauri: "planning_finance_budgets_list",
    protocol: "planning.finance.budgets.list",
  },
  financeProjection: { tauri: "planning_finance_projection", protocol: "planning.finance.projection" },
  financeCategories: { tauri: "planning_finance_categories", protocol: "planning.finance.categories" },
  financeStatistics: {
    tauri: "planning_finance_statistics",
    protocol: "planning.finance.statistics",
  },
  financeOperationGet: {
    tauri: "planning_finance_operation_get",
    protocol: "planning.finance.operation.get",
  },
} satisfies Record<string, PlanningCommand>);

export class PlanningReadInvalidatedError extends Error {
  readonly code = "planning.read_invalidated";
  constructor() {
    super("Planning read was superseded by a newer revision");
    this.name = "PlanningReadInvalidatedError";
  }
}

export class PlanningScopeClosedError extends Error {
  readonly code = "planning.scope_closed";
  constructor() {
    super("Planning runtime scope has closed");
    this.name = "PlanningScopeClosedError";
  }
}

function freezeResult<T>(value: T): PlanningReadonly<T> {
  if (value !== null && typeof value === "object") {
    for (const member of Object.values(value)) freezeResult(member);
    Object.freeze(value);
  }
  return value as PlanningReadonly<T>;
}

export function createPlanningRuntime(
  options: Readonly<{
    scopeKey: string;
    preferenceScope?: string;
    invoke: PlanningCommandInvoker;
    subscribeChanged?: (
      listener: (change: PlanningChange) => void,
    ) => () => void;
  }>,
): PlanningRuntimePort {
  let closed = false;
  let cursor = 0;
  let publishedCursor = 0;
  let generation = 0;
  let hostSubscription = 0;
  let releaseHostListener: (() => void) | undefined;
  const listeners = new Set<(change: PlanningChange) => void>();
  const pendingReads = new Map<string, Promise<unknown>>();

  const ensureOpen = () => {
    if (closed) throw new PlanningScopeClosedError();
  };

  const publish = (nextCursor: number) => {
    if (
      closed ||
      !Number.isSafeInteger(nextCursor) ||
      nextCursor <= publishedCursor
    )
      return;
    cursor = Math.max(cursor, nextCursor);
    publishedCursor = nextCursor;
    generation += 1;
    const change = Object.freeze({
      scopeKey: options.scopeKey,
      changeCursor: nextCursor,
    });
    for (const listener of Array.from(listeners)) {
      if (!listeners.has(listener)) continue;
      try {
        listener(change);
      } catch {
        // A view observer must not alter the result of a committed operation.
      }
    }
  };

  const read = <Request, Response extends { change_cursor: number }>(
    command: PlanningCommand,
    request: Request,
  ): Promise<PlanningReadonly<Response>> => {
    if (closed) return Promise.reject(new PlanningScopeClosedError());
    const key = `${generation}:${command.protocol}:${JSON.stringify(request)}`;
    const pending = pendingReads.get(key);
    if (pending !== undefined)
      return pending as Promise<PlanningReadonly<Response>>;
    const operation = (async () => {
      let result = await options.invoke<Request, Response>(
        command.tauri,
        command.protocol,
        request,
      );
      ensureOpen();
      // Only a proved read/write race spends a second read, never ordinary reads.
      if (result.change_cursor < cursor) {
        result = await options.invoke<Request, Response>(
          command.tauri,
          command.protocol,
          request,
        );
        ensureOpen();
        if (result.change_cursor < cursor)
          throw new PlanningReadInvalidatedError();
      }
      cursor = Math.max(cursor, result.change_cursor);
      return freezeResult(result);
    })();
    pendingReads.set(key, operation);
    void operation.then(
      () => {
        if (pendingReads.get(key) === operation) pendingReads.delete(key);
      },
      () => {
        if (pendingReads.get(key) === operation) pendingReads.delete(key);
      },
    );
    return operation;
  };

  const mutate = async <Request>(
    command: PlanningCommand,
    request: Request,
  ) => {
    ensureOpen();
    const result = await options.invoke<Request, PlanningMutationResult>(
      command.tauri,
      command.protocol,
      request,
    );
    const frozen = freezeResult(result);
    publish(result.receipt.change_cursor);
    return frozen;
  };
  const plain = async <Request, Response>(
    command: PlanningCommand,
    request: Request,
  ): Promise<PlanningReadonly<Response>> => {
    ensureOpen();
    const result = await options.invoke<Request, Response>(
      command.tauri,
      command.protocol,
      request,
    );
    ensureOpen();
    return freezeResult(result);
  };
  const resourceMutate = async <
    Request,
    Response extends { receipt: { change_cursor: number } },
  >(
    command: PlanningCommand,
    request: Request,
  ): Promise<PlanningReadonly<Response>> => {
    ensureOpen();
    const result = await options.invoke<Request, Response>(
      command.tauri,
      command.protocol,
      request,
    );
    publish(result.receipt.change_cursor);
    return freezeResult(result);
  };

  const runtime: PlanningRuntimePort = {
    scopeKey: options.scopeKey,
    preferenceScope: options.preferenceScope ?? options.scopeKey,
    inspect: (request) =>
      read<PlanningInspectRequest, PlanningInspectResult>(
        PLANNING_COMMANDS.inspect,
        request,
      ),
    calendarList: (request) =>
      read<PlanningCalendarListRequest, PlanningListResult>(
        PLANNING_COMMANDS.calendarList,
        request,
      ),
    itemsList: (request) =>
      read<PlanningItemsListRequest, PlanningListResult>(
        PLANNING_COMMANDS.itemsList,
        request,
      ),
    get: (request) =>
      read<PlanningItemGetRequest, PlanningItemGetResult>(
        PLANNING_COMMANDS.get,
        request,
      ),
    taskTreeGet: (request) => read(PLANNING_COMMANDS.taskTreeGet, request),
    itemDelete: (request) => mutate(PLANNING_COMMANDS.itemDelete, request),
    operationGet: async (request) => {
      ensureOpen();
      const result = await options.invoke<
        PlanningOperationGetRequest,
        PlanningOperationGetResult
      >(
        PLANNING_COMMANDS.operationGet.tauri,
        PLANNING_COMMANDS.operationGet.protocol,
        request,
      );
      ensureOpen();
      if (result.receipt !== null) publish(result.receipt.change_cursor);
      return freezeResult(result);
    },
    resolveLocalTime: async (request) => {
      ensureOpen();
      const result = await options.invoke<
        PlanningLocalTimeResolveRequest,
        PlanningLocalTimeResolveResult
      >(
        PLANNING_COMMANDS.resolveLocalTime.tauri,
        PLANNING_COMMANDS.resolveLocalTime.protocol,
        request,
      );
      ensureOpen();
      return freezeResult(result);
    },
    eventCreate: (request) => mutate(PLANNING_COMMANDS.eventCreate, request),
    eventUpdate: (request) => mutate(PLANNING_COMMANDS.eventUpdate, request),
    taskCreate: (request) => mutate(PLANNING_COMMANDS.taskCreate, request),
    taskUpdate: (request) => mutate(PLANNING_COMMANDS.taskUpdate, request),
    taskComplete: (request) => mutate(PLANNING_COMMANDS.taskComplete, request),
    archive: (request) => mutate(PLANNING_COMMANDS.archive, request),
    restore: (request) => mutate(PLANNING_COMMANDS.restore, request),
    recurrenceList: (request) =>
      read(PLANNING_COMMANDS.recurrenceList, request),
    recurrencePreview: (request) =>
      plain(PLANNING_COMMANDS.recurrencePreview, request),
    recurrenceSet: (request) =>
      resourceMutate(PLANNING_COMMANDS.recurrenceSet, request),
    recurrenceState: (request) =>
      resourceMutate(PLANNING_COMMANDS.recurrenceState, request),
    occurrenceChange: (request) =>
      resourceMutate(PLANNING_COMMANDS.occurrenceChange, request),
    scheduleOperationGet: async (request) => {
      const result = await plain<
        PlanningOperationGetRequest,
        Contracts.PlanningScheduleOperationGetResult
      >(PLANNING_COMMANDS.scheduleOperationGet, request);
      if (result.receipt !== null) publish(result.receipt.change_cursor);
      return result;
    },
    financeSettingsGet: (request) =>
      read(PLANNING_COMMANDS.financeSettingsGet, request),
    financeSettingsUpdate: (request) =>
      resourceMutate(PLANNING_COMMANDS.financeSettingsUpdate, request),
    financeRecordCreate: (request) =>
      resourceMutate(PLANNING_COMMANDS.financeRecordCreate, request),
    financeRecordUpdate: (request) =>
      resourceMutate(PLANNING_COMMANDS.financeRecordUpdate, request),
    financeRecordsList: (request) =>
      read(PLANNING_COMMANDS.financeRecordsList, request),
    financeGet: (request) => read(PLANNING_COMMANDS.financeGet, request),
    financeArchive: (request) =>
      resourceMutate(PLANNING_COMMANDS.financeArchive, request),
    financeRestore: (request) =>
      resourceMutate(PLANNING_COMMANDS.financeRestore, request),
    financeBudgetCreate: (request) =>
      resourceMutate(PLANNING_COMMANDS.financeBudgetCreate, request),
    financeBudgetUpdate: (request) =>
      resourceMutate(PLANNING_COMMANDS.financeBudgetUpdate, request),
    financeBudgetsList: (request) =>
      read(PLANNING_COMMANDS.financeBudgetsList, request),
    financeProjection: (request) => read(PLANNING_COMMANDS.financeProjection, request),
    financeCategories: (request) => read(PLANNING_COMMANDS.financeCategories, request),
    financeStatistics: (request) =>
      read(PLANNING_COMMANDS.financeStatistics, request),
    financeOperationGet: async (request) => {
      const result = await plain<
        PlanningOperationGetRequest,
        Contracts.PlanningFinanceOperationGetResult
      >(PLANNING_COMMANDS.financeOperationGet, request);
      if (result.receipt !== null) publish(result.receipt.change_cursor);
      return result;
    },
    subscribeChanged: (listener) => {
      ensureOpen();
      listeners.add(listener);
      if (listeners.size === 1 && options.subscribeChanged !== undefined) {
        const subscription = ++hostSubscription;
        try {
          releaseHostListener = options.subscribeChanged((change) => {
            if (
              subscription === hostSubscription &&
              listeners.size > 0 &&
              change.scopeKey === options.scopeKey
            ) {
              publish(change.changeCursor);
            }
          });
        } catch {
          // On-demand reads and write receipts remain usable without host events.
        }
      }
      let subscribed = true;
      return () => {
        if (!subscribed) return;
        subscribed = false;
        listeners.delete(listener);
        if (listeners.size === 0) {
          hostSubscription += 1;
          try {
            releaseHostListener?.();
          } catch {
            /* Teardown cannot re-open a scope. */
          }
          releaseHostListener = undefined;
        }
      };
    },
    dispose: () => {
      if (closed) return;
      closed = true;
      hostSubscription += 1;
      listeners.clear();
      pendingReads.clear();
      try {
        releaseHostListener?.();
      } catch {
        /* Teardown cannot re-open a scope. */
      }
      releaseHostListener = undefined;
      clearPlanningOperations(runtime);
      clearPlanningResourceOperations(runtime);
    },
  };
  return runtime;
}

export function planningPrecondition(
  item: Pick<PlanningItem, "item_id" | "revision">,
): RevisionedWritePrecondition {
  return {
    target_type: "planning.item",
    target_id: item.item_id,
    expected_revision: item.revision,
  };
}

export function createPlanningMutationId(): string {
  return `planning-${globalThis.crypto.randomUUID()}`;
}
