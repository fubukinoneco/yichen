import { createRoot } from "react-dom/client";
import type * as Contracts from "../../../../.tmp/yichen-contracts/index.js";
import type {
  PlanningItem,
  PlanningItemSummary,
  PlanningListFilters,
  PlanningListResult,
  PlanningLocalTimeResolveResult,
  PlanningMutationAction,
  PlanningMutationResult,
  PlanningOperationReceipt,
} from "../../../../.tmp/yichen-contracts/index.js";
import tokensCss from "../../src/design/tokens.css?inline";
import {
  addPlanningDays,
  createPlanningDateFormatter,
} from "../../src/modules/planning/calendar/dates.js";
import {
  createPlanningRuntime,
  type PlanningChange,
  type PlanningCommandInvoker,
  type PlanningOpenTarget,
} from "../../src/modules/planning/index.js";
import { PlanningPage } from "../../src/modules/planning/planning-page.js";
import { PlanningSidebar } from "../../src/modules/planning/planning-sidebar.js";

// Protocol-shaped UI replies, not a substitute for the separately tested native store.
const fixtureParameters = new URLSearchParams(location.search);
const manualReview = fixtureParameters.get("review") === "manual";
const timeZone = "Asia/Hong_Kong";
const now = manualReview ? Date.UTC(2026, 9, 11, 4) : Date.now();
const today = createPlanningDateFormatter(timeZone)(now).date;
const base: PlanningItem = {
  item_id: "fixture-task",
  kind: "task",
  title: "整理研究资料",
  body: "整理来源、对比研究结论，并形成可追踪的资料目录。",
  notes: "完整备注，不能从列表摘要覆盖。",
  schedule: null,
  task_status: "todo",
  parent_task_id: null,
  task_date: today,
  task_has_children: false,
  effectively_archived: false,
  completed_at_unix_ms: null,
  archived_at_unix_ms: null,
  created_at_unix_ms: now,
  updated_at_unix_ms: now,
  revision: 1,
};
let records: PlanningItem[] = [
  base,
  {
    ...base,
    item_id: "fixture-event",
    kind: "event",
    title: "例行讨论",
    task_status: null,
    task_date: null,
    schedule: {
      kind: "all_day",
      start_date: today,
      end_date: addPlanningDays(today, 1),
    },
  },
  {
    ...base,
    item_id: "fixture-undated",
    title: "一个需要完整换行显示、不应该越过窗口边界的较长无日期任务标题",
    schedule: null,
    task_date: null,
  },
  {
    ...base,
    item_id: "fixture-tree",
    kind: "task",
    title: "项目研究与资料整理任务",
    task_status: "in_progress",
    schedule: null,
    task_date: null,
    task_has_children: true,
  },
  ...["a", "b"].flatMap((branch, index) => [
    {
      ...base,
      item_id: `fixture-branch-${branch}`,
      title: `研究阶段 ${branch.toUpperCase()}`,
      parent_task_id: "fixture-tree",
      task_date: null,
      task_has_children: true,
      task_status: "in_progress" as const,
    },
    {
      ...base,
      item_id: `fixture-leaf-${branch}-1`,
      title: `阶段 ${branch.toUpperCase()} 已完成资料`,
      parent_task_id: `fixture-branch-${branch}`,
      task_date: null,
      task_status: "completed" as const,
      completed_at_unix_ms: now,
    },
    {
      ...base,
      item_id: `fixture-leaf-${branch}-2`,
      title: `阶段 ${branch.toUpperCase()} 待完成资料`,
      parent_task_id: `fixture-branch-${branch}`,
      task_date: index === 0 ? today : null,
    },
  ]),
  {
    ...base,
    item_id: "fixture-future-event",
    kind: "event",
    title: "未来研究讨论",
    task_status: null,
    task_date: null,
    schedule: {
      kind: "all_day",
      start_date: addPlanningDays(today, 3),
      end_date: addPlanningDays(today, 4),
    },
  },
  {
    ...base,
    item_id: "fixture-horizon-event",
    kind: "event",
    title: "八天范围内讨论",
    task_status: null,
    task_date: null,
    schedule: {
      kind: "all_day",
      start_date: addPlanningDays(today, 7),
      end_date: addPlanningDays(today, 8),
    },
  },
  { ...base, item_id: "fixture-archived-task", title: "已归档研究任务", archived_at_unix_ms: now - 1000, effectively_archived: true },
  { ...base, item_id: "fixture-archived-event", kind: "event", task_status: null, task_date: null, title: "已归档单次讨论", archived_at_unix_ms: now - 1000, effectively_archived: true,
    schedule: { kind: "all_day", start_date: addPlanningDays(today, -2), end_date: addPlanningDays(today, -1) } },
];
if (manualReview) {
  records = records.map((item) => ({
    ...item,
    ...(item.kind === "task" ? {
      body: `任务正文：${item.title}。保留独立内容与来源。`,
      notes: `任务备注：${item.title}。这是与正文分开的说明。`,
    } : {}),
    ...(item.item_id === "fixture-archived-task" ? { task_has_children: true } : {}),
  }));
  records.push({
    ...base,
    item_id: "fixture-archived-child",
    title: "已归档研究子任务",
    body: "归档分支的独立子任务正文。",
    notes: "归档分支的独立子任务备注。",
    parent_task_id: "fixture-archived-task",
    task_date: null,
    archived_at_unix_ms: now - 1000,
    effectively_archived: true,
  });
}
let cursor = 0;
let target: PlanningOpenTarget | undefined;
let surface = fixtureParameters.get("surface") ?? "page";
const counts: Record<string, number> = {};
const calls: Array<{ tauri: string; protocol: string; payload: unknown }> = [];
const queuedResults = new Map<string, unknown[]>();
const queuedFailures = new Map<string, unknown[]>();
const receipts = new Map<string, PlanningOperationReceipt>();
const resourceReceipts = new Map<
  string,
  { mutation_id: string; change_cursor: number }
>();
const readProjections = new Map<string, Record<string, unknown>>();
const changeListeners = new Set<(change: PlanningChange) => void>();
const heldReads = new Map<string, Array<() => void>>();
const blockedCommands = new Set<string>();
const fixtureBudgets: Contracts.PlanningBudgetStatus[] = [
  {
    budget: {
      budget_id: "fixture-normal-budget",
      title: "研究材料预算",
      period_start_date: today,
      period_end_date: addPlanningDays(today, 8),
      limit: { currency: "CNY", amount: "500.00" },
      category: "研究",
      archived_at_unix_ms: null,
      created_at_unix_ms: now,
      updated_at_unix_ms: now,
      revision: 1,
    },
    expense: "125.00",
    remaining: "375.00",
    exceeded: false,
    filtered_expense: "75.00",
  },
  {
    budget: {
      budget_id: "fixture-exceeded-budget",
      title: "侧栏超额预算",
      period_start_date: today,
      period_end_date: addPlanningDays(today, 8),
      limit: { currency: "CNY", amount: "100.00" },
      category: null,
      archived_at_unix_ms: null,
      created_at_unix_ms: now,
      updated_at_unix_ms: now,
      revision: 1,
    },
    expense: "125.00",
    remaining: "-25.00",
    exceeded: true,
    filtered_expense: "75.00",
  },
];
const fixtureFinanceRecords: Contracts.PlanningFinanceRecord[] = [
  {
    record_id: "fixture-record",
    money: { currency: "CNY", amount: "125.00" },
    manual_conversion: null,
    date: today,
    direction: "expense",
    title: "研究材料与设备配件的完整长标题",
    notes: "财务完整备注",
    category: "研究",
    archived_at_unix_ms: null,
    created_at_unix_ms: now,
    updated_at_unix_ms: now,
    revision: 1,
  },
  {
    record_id: "fixture-income",
    money: { currency: "USD", amount: "300.00" },
    manual_conversion: null,
    date: today,
    direction: "income",
    title: "研究补助",
    notes: "",
    category: null,
    archived_at_unix_ms: null,
    created_at_unix_ms: now,
    updated_at_unix_ms: now,
    revision: 1,
  },
];
const fixtureTotals = [
  { currency: "CNY", income: "200.00", expense: "125.00", net: "75.00" },
  { currency: "USD", income: "300.00", expense: "17.50", net: "282.50" },
  { currency: "HKD", income: "1000.00", expense: "888.88", net: "111.12" },
];
const fixtureFinanceSecondPage: Contracts.PlanningFinanceRecord[] = [{
  ...fixtureFinanceRecords[1]!,
  record_id: "fixture-second-page-record",
  title: "第二页的交通费用",
  money: { currency: "USD", amount: "17.5000" },
  direction: "expense",
  notes: "这是预设第二页，不模拟 SQL 或金额计算。",
  category: "交通",
}];
const fixtureFutureSchedule: Contracts.PlanningSchedule = {
  kind: "all_day", start_date: addPlanningDays(today, 4), end_date: addPlanningDays(today, 5),
};
const fixtureSeries: Contracts.PlanningRecurrenceSeries[] = manualReview ? [{
  series_id: "fixture-weekly-series", item_id: "fixture-event", time_zone: timeZone,
  anchor_schedule: { kind: "all_day", start_date: today, end_date: addPlanningDays(today, 1) },
  rule: { kind: "interval", frequency: "weekly", interval: 1, weekdays: [], month_days: [], count: null, until_date: null },
  state: "active", revision: 3, created_at_unix_ms: now, updated_at_unix_ms: now,
}] : [];
const fixtureUpcoming: Contracts.PlanningOccurrence[] = manualReview ? [{
  occurrence_id: "fixture-future-1", series_id: "fixture-weekly-series", item_id: "fixture-event",
  title: "未来重复讨论（系列保留）", kind: "event", original_schedule: fixtureFutureSchedule,
  schedule: fixtureFutureSchedule, status: "pending", revision: 1,
}] : [];
let fixtureHistory: Contracts.PlanningOccurrence[] = [{ occurrence_id: "fixture-history-1", series_id: "fixture-weekly-series", item_id: "fixture-event", title: "历史重复讨论", kind: "event",
  original_schedule: { kind: "all_day", start_date: addPlanningDays(today, -3), end_date: addPlanningDays(today, -2) },
  schedule: { kind: "all_day", start_date: addPlanningDays(today, -3), end_date: addPlanningDays(today, -2) }, status: "archived", revision: 1 }];

function summary(item: PlanningItem): PlanningItemSummary {
  return {
    item_id: item.item_id,
    kind: item.kind,
    title: item.title,
    body_preview: item.body.slice(0, 160),
    notes_preview: item.notes.slice(0, 160),
    schedule: item.schedule === null ? null : { ...item.schedule },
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

function list(items: PlanningItem[]): PlanningListResult {
  return {
    items: items.map(summary),
    next_cursor: null,
    task_progress: items
      .filter((item) => item.kind === "task")
      .map((item) => taskProgress(item)),
    change_cursor: cursor,
  };
}

function taskProgress(item: PlanningItem): Contracts.PlanningTaskProgress {
  const leaves = (id: string): PlanningItem[] => {
    const children = records.filter(
      (value) => value.parent_task_id === id && !value.effectively_archived,
    );
    if (children.length === 0) {
      const current = records.find((value) => value.item_id === id);
      return current === undefined || current.task_has_children
        ? []
        : [current];
    }
    return children.flatMap((value) => leaves(value.item_id));
  };
  const values = leaves(item.item_id);
  return {
    task_id: item.item_id,
    total_leaf_tasks: values.length,
    completed_leaf_tasks: values.filter(
      (value) => value.task_status === "completed",
    ).length,
  };
}

function filtered(
  items: PlanningItem[],
  filters: PlanningListFilters,
): PlanningItem[] {
  return items.filter(
    (item) =>
      (filters.archive === "all" ||
        (filters.archive === "archived"
          ? item.effectively_archived
          : !item.effectively_archived)) &&
      (filters.kinds.length === 0 || filters.kinds.includes(item.kind)) &&
      (item.kind !== "task" ||
        filters.task_statuses.length === 0 ||
        (item.task_status !== null &&
          filters.task_statuses.includes(item.task_status))) &&
      (!filters.undated_only ||
        (item.kind === "task" && item.task_date === null)) &&
      (!filters.roots_only ||
        (item.kind === "task" && item.parent_task_id === null)) &&
      (filters.parent_task_id === null ||
        item.parent_task_id === filters.parent_task_id),
  );
}

const actionNames: Readonly<Record<string, PlanningMutationAction>> = {
  "planning.event.create": "event_create",
  "planning.event.update": "event_update",
  "planning.task.create": "task_create",
  "planning.task.update": "task_update",
  "planning.task.complete": "task_complete",
  "planning.archive": "item_archive",
  "planning.restore": "item_restore",
  "planning.item.delete": "item_delete",
};

const invoke: PlanningCommandInvoker = async <Request, Response>(
  tauri: string,
  protocol: string,
  payload: Request,
): Promise<Response> => {
  calls.push({ tauri, protocol, payload });
  counts[protocol] = (counts[protocol] ?? 0) + 1;
  if (blockedCommands.has(protocol))
    await new Promise<void>((resolve) => {
      const pending = heldReads.get(protocol) ?? [];
      pending.push(resolve);
      heldReads.set(protocol, pending);
    });
  const failure = queuedFailures.get(protocol)?.shift();
  if (failure !== undefined) throw failure;
  const queuedValue = queuedResults.get(protocol)?.shift();
  const queued =
    typeof queuedValue === "function"
      ? queuedValue(requestPayload(payload))
      : queuedValue;
  if (queued !== undefined) {
    if (queued !== null && typeof queued === "object") {
      const value = queued as {
        change_cursor?: number;
        receipt?: PlanningOperationReceipt;
      };
      if (typeof value.change_cursor === "number")
        cursor = Math.max(cursor, value.change_cursor);
      if (value.receipt !== undefined) {
        cursor = Math.max(cursor, value.receipt.change_cursor);
        receipts.set(value.receipt.mutation_id, value.receipt);
        resourceReceipts.set(value.receipt.mutation_id, value.receipt);
      }
    }
    return queued as Response;
  }
  const request = payload as Record<string, unknown>;
  const projection = readProjections.get(protocol);
  if (projection !== undefined)
    return {
      ...structuredClone(projection),
      change_cursor: cursor,
    } as Response;
  let result: unknown;
  if (protocol === "planning.calendar.list") {
    const range = request.range as Contracts.PlanningDateRange;
    result = list(
      filtered(records, request.filters as PlanningListFilters).filter(
        (item) =>
          item.kind === "task"
            ? item.task_date !== null &&
              item.task_date >= range.start_date &&
              item.task_date < range.end_date
            : item.schedule?.kind === "all_day"
              ? item.schedule.start_date < range.end_date &&
                item.schedule.end_date > range.start_date
              : item.schedule?.kind === "timed" &&
                createPlanningDateFormatter(range.time_zone)(
                  item.schedule.start_unix_ms,
                ).date < range.end_date,
      ),
    );
  } else if (protocol === "planning.items.list") {
    const filters = request.filters as PlanningListFilters;
    // Only preset branches for view fixtures; pagination/filter semantics are native tests.
    result = list(filtered(records, filters));
  } else if (protocol === "planning.inspect")
    result = {
      range: request.range,
      calendar: list(
        records.filter(
          (item) => item.kind === "event" || item.task_date !== null,
        ),
      ),
      tasks: list(
        records.filter(
          (item) => item.kind === "task" && item.parent_task_id === null,
        ),
      ),
      change_cursor: cursor,
    };
  else if (protocol === "planning.item.get") {
    const item = records.find((item) => item.item_id === request.item_id);
    if (item === undefined)
      throw Object.assign(new Error("Not found"), {
        code: "planning.item_not_found",
      });
    result = {
      item: {
        ...item,
        schedule: item.schedule === null ? null : { ...item.schedule },
      },
      task_progress: item.kind === "task" ? taskProgress(item) : null,
      change_cursor: cursor,
    };
  } else if (protocol === "planning.task.tree.get") {
    let root = records.find((item) => item.item_id === request.task_id);
    if (root === undefined) throw new Error("Unknown fixture task");
    while (root.parent_task_id !== null) {
      const parent = records.find((item) => item.item_id === root?.parent_task_id);
      if (parent === undefined) break;
      root = parent;
    }
    const ids = new Set([root.item_id]);
    for (let changed = true; changed;) {
      changed = false;
      for (const item of records) if (item.parent_task_id !== null && ids.has(item.parent_task_id) && !ids.has(item.item_id)) { ids.add(item.item_id); changed = true; }
    }
    const items = records.filter((item) => ids.has(item.item_id));
    result = { root_task_id: root.item_id, items, task_progress: items.map(taskProgress), change_cursor: cursor } satisfies Contracts.PlanningTaskTreeGetResult;
  } else if (protocol === "planning.operation.get")
    result = { receipt: receipts.get(String(request.mutation_id)) ?? null };
  else if (protocol === "planning.local_time.resolve")
    result = {
      status: "unique",
      candidate: { unix_ms: now, offset_seconds: 28800 },
    } satisfies PlanningLocalTimeResolveResult;
  else if (protocol === "planning.recurrence.list")
    result = {
      series: fixtureSeries,
      occurrences: request.archive === "archived" ? fixtureHistory : fixtureUpcoming,
      has_more: false,
      change_cursor: cursor,
    } satisfies Contracts.PlanningRecurrenceListResult;
  else if (protocol === "planning.recurrence.preview")
    result = {
      schedules: [],
      has_more: false,
      warning_codes: [],
    } satisfies Contracts.PlanningRecurrencePreviewResult;
  else if (protocol === "planning.finance.settings.get")
    result = {
      settings: {
        default_currency: "CNY",
        revision: 0,
        updated_at_unix_ms: now,
      },
      change_cursor: cursor,
    } satisfies Contracts.PlanningFinanceSettingsResult;
  else if (protocol === "planning.finance.records.list")
    result = {
      records: fixtureFinanceRecords,
      next_cursor: null,
      change_cursor: cursor,
    } satisfies Contracts.PlanningFinanceRecordsListResult;
  else if (protocol === "planning.finance.budgets.list")
    result = {
      budgets: fixtureBudgets,
      next_cursor: null,
      change_cursor: cursor,
    } satisfies Contracts.PlanningBudgetsListResult;
  else if (protocol === "planning.finance.categories")
    result = { categories: ["研究", "交通", "餐饮"], has_more: false, change_cursor: cursor } satisfies Contracts.PlanningFinanceCategoriesResult;
  else if (protocol === "planning.finance.projection") {
    const secondPage = manualReview && (request.records_page as Contracts.PageRequest).cursor === "fixture-record-page-2";
    result = {
      filter: request.filter as Contracts.PlanningFinanceFilter,
      records: { records: secondPage ? fixtureFinanceSecondPage : fixtureFinanceRecords, next_cursor: manualReview && !secondPage ? "fixture-record-page-2" : null, change_cursor: cursor },
      budgets: { budgets: fixtureBudgets, next_cursor: null, change_cursor: cursor },
      totals: fixtureTotals, days: [ { date: today, totals: fixtureTotals, record_count: 125 } ],
      categories: [ { category: "研究", totals: [fixtureTotals[0]!], record_count: 100 }, { category: "交通", totals: [fixtureTotals[1]!], record_count: 20 }, { category: "餐饮", totals: [fixtureTotals[2]!], record_count: 5 } ],
      budget_totals: [ { currency: "CNY", budget_count: 2, total_limits: "600.00" } ],
      budget_categories: [ { category: "研究", currency: "CNY", budget_count: 1, total_limits: "500.00" }, { category: null, currency: "CNY", budget_count: 1, total_limits: "100.00" } ],
      budget_periods: [ { date: today, currency: "CNY", budget_count: 2, total_limits: "600.00" } ],
      record_count: 125, budget_count: 2, change_cursor: cursor,
    } satisfies Contracts.PlanningFinanceProjectionResult;
  }
  else if (protocol === "planning.finance.statistics")
    result = {
      range: request.range as Contracts.PlanningDateRange,
      totals: fixtureTotals,
      days: [
        {
          date: today,
          totals: fixtureTotals,
          record_count: fixtureFinanceRecords.length,
        },
      ],
      change_cursor: cursor,
    } satisfies Contracts.PlanningFinanceStatisticsResult;
  else if (protocol === "planning.finance.get") {
    if (request.kind === "budget") {
      const budget = fixtureBudgets.find(
        (value) => value.budget.budget_id === request.entity_id,
      );
      if (budget === undefined) throw new Error("Unknown fixture budget");
      result = {
        entity: {
          kind: "budget",
          value: budget,
        },
        change_cursor: cursor,
      } satisfies Contracts.PlanningFinanceGetResult;
    } else {
      const record = fixtureFinanceRecords.find(
        (value) => value.record_id === request.entity_id,
      );
      if (record === undefined)
        throw new Error("Unknown fixture finance record");
      result = {
        entity: {
          kind: "record",
          value: record,
        },
        change_cursor: cursor,
      } satisfies Contracts.PlanningFinanceGetResult;
    }
  } else if (
    protocol === "planning.schedule.operation.get" ||
    protocol === "planning.finance.operation.get"
  )
    result = {
      receipt: resourceReceipts.get(String(request.mutation_id)) ?? null,
    };
  else if (protocol === "planning.occurrence.change" && request.action === "delete") {
    const occurrence = fixtureHistory.find((value) => value.occurrence_id === request.occurrence_id);
    if (occurrence === undefined) throw new Error("Unknown fixture history");
    fixtureHistory = fixtureHistory.filter((value) => value !== occurrence);
    cursor += 1;
    const receipt = { mutation_id: String(request.mutation_id), operation: protocol, result: { kind: "occurrence" as const, occurrence: { ...occurrence, status: "deleted" as const, revision: occurrence.revision + 1 } }, change_cursor: cursor, committed_at_unix_ms: now };
    resourceReceipts.set(receipt.mutation_id, receipt);
    result = { receipt, replayed: false } satisfies Contracts.PlanningScheduleMutationResult;
  }
  else {
    const action = actionNames[protocol];
    if (action === undefined)
      throw new Error(`Unexpected fixture command: ${protocol}`);
    cursor += 1;
    let item =
      records.find(
        (value) =>
          value.item_id ===
          (request.precondition as { target_id?: string } | undefined)
            ?.target_id,
      ) ?? base;
    if (action === "task_create" || action === "event_create") {
      item = {
        ...base,
        item_id: `fixture-created-${cursor}`,
        kind: action === "task_create" ? "task" : "event",
        title: String(request.title),
        notes: String(request.notes ?? ""),
        body: String(request.body ?? ""),
        schedule:
          action === "event_create"
            ? (request.schedule as Contracts.PlanningSchedule)
            : null,
        task_date: (request.task_date as string | null) ?? null,
        parent_task_id: (request.parent_task_id as string | null) ?? null,
        task_status: action === "task_create" ? "todo" : null,
      };
      records.push(item);
      if (item.parent_task_id !== null)
        records = records.map((value) =>
          value.item_id === item.parent_task_id
            ? { ...value, task_has_children: true }
            : value,
        );
    } else {
      item = {
        ...item,
        revision: item.revision + 1,
        updated_at_unix_ms: Date.now(),
      };
      if (action === "task_update" || action === "event_update")
        item = {
          ...item,
          title: String(request.title),
          notes: String(request.notes),
          ...(action === "task_update"
            ? {
                body: String(request.body),
                task_date: request.task_date as string | null,
                parent_task_id: request.parent_task_id as string | null,
              }
            : { schedule: request.schedule as Contracts.PlanningSchedule }),
        };
      if (action === "task_complete")
        item = {
          ...item,
          task_status: request.completed ? "completed" : "todo",
          completed_at_unix_ms: request.completed ? Date.now() : null,
        };
      if (action === "item_archive" || action === "item_restore")
        item = {
          ...item,
          archived_at_unix_ms: action === "item_archive" ? Date.now() : null,
          effectively_archived: action === "item_archive",
        };
      records = records.map((value) =>
        value.item_id === item.item_id ? item : value,
      );
      if (action === "item_delete") {
        const ids = new Set([item.item_id]);
        for (let changed = true; changed;) {
          changed = false;
          for (const value of records) if (value.parent_task_id !== null && ids.has(value.parent_task_id) && !ids.has(value.item_id)) { ids.add(value.item_id); changed = true; }
        }
        records = records.filter((value) => !ids.has(value.item_id));
      }
    }
    records = records.map((value) => {
      if (!value.task_has_children) return value;
      const progress = taskProgress(value);
      return {
        ...value,
        task_status:
          progress.total_leaf_tasks > 0 &&
          progress.completed_leaf_tasks === progress.total_leaf_tasks
            ? "completed"
            : progress.completed_leaf_tasks > 0
              ? "in_progress"
              : "todo",
      };
    });
    const receipt: PlanningOperationReceipt = {
      mutation_id: String(request.mutation_id),
      action,
      item: {
        ...item,
        schedule: item.schedule === null ? null : { ...item.schedule },
      },
      change_cursor: cursor,
      committed_at_unix_ms: now,
    };
    receipts.set(receipt.mutation_id, receipt);
    result = { receipt, replayed: false } satisfies PlanningMutationResult;
  }
  return result as Response;
};

function requestPayload(value: unknown): Record<string, unknown> {
  return value as Record<string, unknown>;
}
function createFixtureRuntime(scopeKey: string) {
  return createPlanningRuntime({
    scopeKey,
    preferenceScope: scopeKey,
    invoke,
    subscribeChanged: (listener) => {
      changeListeners.add(listener);
      return () => {
        changeListeners.delete(listener);
      };
    },
  });
}
let runtime = createFixtureRuntime("fixture:local:a");
const analysisMessages: string[] = [];
let analysisAccepted = true;
const host = document.getElementById("root");
if (host === null) throw new Error("fixture.root_missing");
const root = createRoot(host);
const style = document.createElement("style");
style.textContent = `${tokensCss}\nhtml,body{margin:0;min-width:0;background:#f7f9fa}*{box-sizing:border-box}#root{min-height:100vh}.fixture-page{height:100vh}.fixture-sidebar{width:252px;max-width:100%;border-right:1px solid #c4d0d4}.fixture-both{display:grid;grid-template-columns:252px minmax(0,1fr);height:100vh}@media(max-width:600px){.fixture-both{display:flex;flex-direction:column;height:auto}.fixture-both .fixture-page{height:auto;min-height:70vh}}`;
document.head.append(style);
function open(selection?: PlanningOpenTarget) {
  surface = "page";
  target = selection;
  render();
}
function render() {
  const page = (
    <div className="fixture-page">
      <PlanningPage
        runtime={runtime}
        timeZone={timeZone}
        initialDate={today}
        onSendAnalysis={async (text) => { if (analysisAccepted) analysisMessages.push(text); return analysisAccepted; }}
        {...(target === undefined ? {} : { initialTarget: target })}
      />
    </div>
  );
  const sidebar = (
    <div className="fixture-sidebar">
      <PlanningSidebar runtime={runtime} timeZone={timeZone} onOpen={open} />
    </div>
  );
  root.render(
    surface === "sidebar" ? (
      sidebar
    ) : surface === "both" ? (
      <div className="fixture-both">
        {sidebar}
        {page}
      </div>
    ) : (
      page
    ),
  );
}

declare global {
  interface Window {
    planningTest: {
      reviewMode: "manual-review" | "legacy";
      today: string;
      counts: Record<string, number>;
      analysisMessages: string[];
      setAnalysisAcceptance(accepted: boolean): void;
      calls: Array<{ tauri: string; protocol: string; payload: unknown }>;
      records(): PlanningItem[];
      recurrences(): Readonly<{
        series: Contracts.PlanningRecurrenceSeries[];
        upcoming: Contracts.PlanningOccurrence[];
        history: Contracts.PlanningOccurrence[];
      }>;
      open(target?: PlanningOpenTarget): void;
      setSurface(surface: "page" | "sidebar" | "both"): void;
      replaceRecords(items: PlanningItem[]): void;
      queueResult(command: string, result: unknown): void;
      queueMutationResult(
        command: string,
        receipt: Record<string, unknown>,
      ): void;
      setReadProjection(command: string, result: Record<string, unknown>): void;
      failNext(command: string, code: string): void;
      notice(scopeKey?: string): void;
      block(command: string): void;
      release(command: string): void;
      switchScope(): void;
    };
  }
}
window.planningTest = {
  reviewMode: manualReview ? "manual-review" : "legacy",
  today,
  counts,
  analysisMessages,
  setAnalysisAcceptance(accepted) { analysisAccepted = accepted; },
  calls,
  records: () =>
    records.map((item) => ({
      ...item,
      schedule: item.schedule === null ? null : { ...item.schedule },
    })),
  recurrences: () => structuredClone({ series: fixtureSeries, upcoming: fixtureUpcoming, history: fixtureHistory }),
  open,
  setSurface(next) {
    surface = next;
    render();
  },
  replaceRecords(items) {
    records = items.map((item) => ({
      ...item,
      schedule: item.schedule === null ? null : { ...item.schedule },
    }));
    cursor += 1;
    for (const listener of changeListeners)
      listener({ scopeKey: runtime.scopeKey, changeCursor: cursor });
  },
  queueResult(command, result) {
    const queue = queuedResults.get(command) ?? [];
    queue.push(result);
    queuedResults.set(command, queue);
  },
  queueMutationResult(command, receipt) {
    const queue = queuedResults.get(command) ?? [];
    queue.push((request: Record<string, unknown>) => ({
      receipt: { ...receipt, mutation_id: request.mutation_id },
      replayed: false,
    }));
    queuedResults.set(command, queue);
  },
  setReadProjection(command, result) {
    readProjections.set(command, structuredClone(result));
  },
  failNext(command, code) {
    const queue = queuedFailures.get(command) ?? [];
    queue.push(Object.assign(new Error(code), { code }));
    queuedFailures.set(command, queue);
  },
  notice(scopeKey = runtime.scopeKey) {
    cursor += 1;
    for (const listener of changeListeners)
      listener({ scopeKey, changeCursor: cursor });
  },
  block(command) {
    blockedCommands.add(command);
  },
  release(command) {
    blockedCommands.delete(command);
    for (const resolve of heldReads.get(command) ?? []) resolve();
    heldReads.delete(command);
  },
  switchScope() {
    runtime.dispose();
    runtime = createFixtureRuntime("fixture:local:b");
    records = records.map((item) => ({
      ...item,
      title: `新工作区 ${item.title}`,
    }));
    target = undefined;
    render();
  },
};
render();
