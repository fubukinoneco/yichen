import assert from "node:assert/strict";
import test from "node:test";
import type {
  PlanningOccurrence,
  PlanningRecurrenceSeries,
} from "../../../.tmp/yichen-contracts/index.js";
import {
  createPlanningRuntime,
  PLANNING_COMMANDS,
} from "../src/modules/planning/api.js";
import {
  planningCalendarProjection,
  planningOccurrenceCalendarId,
} from "../src/modules/planning/calendar/occurrences.js";
import { shiftPlanningSchedule } from "../src/modules/planning/calendar/reschedule.js";
import { PlanningMutationUncertainError } from "../src/modules/planning/errors.js";
import {
  planningFinancePrecondition,
  planningManualConversion,
  planningMoneyLabel,
} from "../src/modules/planning/finance-fields.js";
import {
  createPlanningRepeatDraft,
  planningRepeatDraftFromRule,
  planningRuleFromRepeatDraft,
} from "../src/modules/planning/repeat-rule.js";
import {
  executePlanningResourceMutation,
  lookupPlanningResourceOperation,
  type PlanningResourceSubmission,
  planningResourceOperations,
  subscribePlanningResourceResults,
} from "../src/modules/planning/resource-operations.js";
import {
  readPlanningViewPreferences,
  writePlanningViewPreferences,
} from "../src/modules/planning/view-preferences.js";
import {
  planningDeferred,
  planningTestItem,
  planningTestSummary,
} from "./planning-fixtures.js";

const schedule = {
  kind: "all_day" as const,
  start_date: "2026-10-02",
  end_date: "2026-10-03",
};
const series: PlanningRecurrenceSeries = {
  series_id: "series-1",
  item_id: "item-1",
  rule: {
    kind: "interval",
    frequency: "weekly",
    interval: 1,
    weekdays: ["fri"],
    month_days: [],
    count: null,
    until_date: null,
  },
  anchor_schedule: schedule,
  time_zone: "Asia/Hong_Kong",
  state: "active",
  revision: 2,
  created_at_unix_ms: 1000,
  updated_at_unix_ms: 1000,
};
const occurrence: PlanningOccurrence = {
  occurrence_id: "occurrence-1",
  series_id: series.series_id,
  item_id: series.item_id,
  title: "Repeat event",
  kind: "event",
  original_schedule: schedule,
  schedule,
  status: "pending",
  revision: 0,
};
function emptyRuntime() {
  return createPlanningRuntime({
    scopeKey: "test:planning:resources",
    invoke: async <Request, Response>(
      _tauri: string,
      _protocol: string,
      _request: Request,
    ): Promise<Response> => {
      throw new Error("Unexpected native command");
    },
  });
}

test("recurrence projection uses actual occurrence facts, not the template schedule", () => {
  const base = planningTestSummary({
    kind: "event",
    task_status: null,
    schedule,
  });
  const result = planningCalendarProjection(
    [base],
    [series],
    [occurrence],
    false,
    "all",
  );
  assert.deepEqual(
    result.map((item) => item.item_id),
    [planningOccurrenceCalendarId(occurrence)],
  );
  assert.equal(result[0]?.revision, 0);
  assert.equal(result[0]?.task_status, null);
  const paused = planningCalendarProjection(
    [base],
    [{ ...series, state: "paused" }],
    [],
    false,
    "all",
  );
  assert.equal(paused.length, 0);
  assert.equal(
    planningCalendarProjection(
      [base],
      [series],
      [{ ...occurrence, status: "skipped" }],
      false,
      "all",
    ).length,
    0,
  );
  assert.equal(
    planningCalendarProjection(
      [base],
      [series],
      [{ ...occurrence, status: "skipped" }],
      true,
      "event",
    ).length,
    1,
  );
  assert.equal(
    planningCalendarProjection([base], [series], [occurrence], true, "task")
      .length,
    0,
  );
  const completedTask = planningTestSummary({
    item_id: "done",
    task_date: "2026-10-02",
    task_status: "completed",
  });
  assert.deepEqual(
    planningCalendarProjection([base, completedTask], null, [], true, "all"),
    [completedTask],
    "unavailable recurrence classification cannot advertise a template as a real event",
  );
  assert.equal(
    planningCalendarProjection([completedTask], [], [], false, "all").length,
    0,
  );
  assert.equal(
    planningCalendarProjection([completedTask], [], [], true, "all").length,
    1,
  );
});

test("repeat draft supports interval, last day, and fixed dates without silently choosing a missing day", () => {
  const draft = createPlanningRepeatDraft("2026-10-02");
  assert.deepEqual(draft.weekdays, ["fri"]);
  assert.throws(() => planningRuleFromRepeatDraft({ ...draft, weekdays: [] }));
  assert.throws(() =>
    planningRuleFromRepeatDraft({
      ...draft,
      frequency: "monthly",
      monthDays: [],
    }),
  );
  assert.throws(() => planningRuleFromRepeatDraft({ ...draft, interval: "0" }));
  const monthly = planningRuleFromRepeatDraft({
    ...draft,
    frequency: "monthly",
    monthDays: [-1, 15],
    interval: "2",
    count: "5",
  });
  assert.deepEqual(monthly, {
    kind: "interval",
    frequency: "monthly",
    interval: 2,
    weekdays: [],
    month_days: [-1, 15],
    count: 5,
    until_date: null,
  });
  assert.deepEqual(
    planningRuleFromRepeatDraft(
      planningRepeatDraftFromRule(monthly, "2026-10-02"),
    ),
    monthly,
  );
  assert.deepEqual(
    planningRuleFromRepeatDraft({
      ...draft,
      mode: "fixed_dates",
      dates: ["2026-10-05", "2026-10-02", "2026-10-05"],
    }),
    { kind: "fixed_dates", dates: ["2026-10-02", "2026-10-05"] },
  );
  assert.deepEqual(
    planningRuleFromRepeatDraft({
      ...draft,
      frequency: "minutely",
      interval: "15",
    }),
    {
      kind: "interval",
      frequency: "minutely",
      interval: 15,
      weekdays: [],
      month_days: [],
      count: null,
      until_date: null,
    },
  );
});

test("manual conversion is opt-in, exact decimal text, and never assumes a 1:1 rate", () => {
  assert.equal(planningManualConversion(false, "USD", "10"), null);
  assert.equal(planningManualConversion(false, "", ""), null);
  assert.throws(() => planningManualConversion(true, "CNY", ""));
  assert.throws(() => planningManualConversion(true, "CNY", "0.0000"));
  assert.throws(() => planningManualConversion(true, "CNY", "1e6"));
  assert.throws(() => planningManualConversion(true, "", "25"));
  assert.deepEqual(
    planningManualConversion(true, "CNY", "9007199254740993.0123"),
    { currency: "CNY", amount: "9007199254740993.0123" },
  );
  assert.equal(
    planningMoneyLabel({ currency: "HKD", amount: "0.10" }),
    "HKD 0.10",
  );
  assert.deepEqual(planningFinancePrecondition("budget", "b-1", 3), {
    target_type: "planning.finance.budget",
    target_id: "b-1",
    expected_revision: 3,
  });
});

test("native command routes preserve finance and recurrence without popup reminder endpoints", () => {
  assert.deepEqual(PLANNING_COMMANDS.financeRecordCreate, {
    tauri: "planning_finance_record_create",
    protocol: "planning.finance.record.create",
  });
  assert.deepEqual(PLANNING_COMMANDS.scheduleOperationGet, {
    tauri: "planning_schedule_operation_get",
    protocol: "planning.schedule.operation.get",
  });
  assert.deepEqual(PLANNING_COMMANDS.recurrencePreview, {
    tauri: "planning_recurrence_preview",
    protocol: "planning.recurrence.preview",
  });
  assert.deepEqual(
    Object.values(PLANNING_COMMANDS).filter((command) =>
      /reminder|missed/.test(command.protocol),
    ),
    [],
  );
});

test("planning runtime has no popup reminder subscription or mutation surface", () => {
  const runtime = emptyRuntime();
  assert.deepEqual(
    Object.keys(runtime).filter((method) => /reminder|missed/i.test(method)),
    [],
  );
  runtime.dispose();
});

test("uncertain resource writes retain the original request and survive closed views until the exact receipt resolves", async () => {
  const runtime = emptyRuntime();
  let sends = 0;
  let lookups = 0;
  let readyReceipt = false;
  const receipt = {
    mutation_id: "resource-1",
    operation: "planning.occurrence.change",
    change_cursor: 2,
  };
  const submission: PlanningResourceSubmission = {
    mutationId: receipt.mutation_id,
    operation: receipt.operation,
    label: "Complete this occurrence",
    send: async () => {
      sends += 1;
      if (sends === 1) throw new Error("Reply lost");
      return { receipt };
    },
    lookup: async () => {
      lookups += 1;
      return { receipt: readyReceipt ? receipt : null };
    },
  };
  await assert.rejects(
    executePlanningResourceMutation(runtime, submission),
    PlanningMutationUncertainError,
  );
  assert.equal(sends, 1);
  assert.equal(lookups, 1);
  assert.equal(planningResourceOperations(runtime)[0]?.status, "uncertain");
  const changedPayload = {
    ...submission,
    send: async () => {
      throw new Error("Changed payload must not run");
    },
  };
  assert.equal(
    (await executePlanningResourceMutation(runtime, changedPayload))
      .mutation_id,
    "resource-1",
  );
  assert.equal(sends, 2);
  assert.equal(planningResourceOperations(runtime).length, 0);
  readyReceipt = true;
  const outcomes: string[] = [];
  subscribePlanningResourceResults(runtime, (value) =>
    outcomes.push(value.status),
  );
  assert.equal(
    (await lookupPlanningResourceOperation(runtime, submission))?.mutation_id,
    "resource-1",
  );
  assert.deepEqual(outcomes, ["committed"]);
  runtime.dispose();
});

test("receipt lookup failures remain uncertain and foreign receipts cannot finish the operation", async () => {
  const runtime = emptyRuntime();
  let available = false;
  const submission: PlanningResourceSubmission = {
    mutationId: "resource-2",
    operation: "record_create",
    label: "Account record",
    send: async () => {
      throw new Error("Reply lost");
    },
    lookup: async () => {
      if (!available) throw new Error("Lookup unavailable");
      return {
        receipt: {
          mutation_id: "foreign",
          action: "record_create",
          change_cursor: 5,
        },
      };
    },
  };
  await assert.rejects(
    executePlanningResourceMutation(runtime, submission),
    PlanningMutationUncertainError,
  );
  await assert.rejects(
    lookupPlanningResourceOperation(runtime, submission),
    PlanningMutationUncertainError,
  );
  assert.equal(planningResourceOperations(runtime)[0]?.status, "uncertain");
  available = true;
  assert.equal(
    await lookupPlanningResourceOperation(runtime, submission),
    null,
  );
  assert.equal(planningResourceOperations(runtime).length, 1);
  const late = planningDeferred<{
    receipt: { mutation_id: string; action: string; change_cursor: number };
  }>();
  const pending = executePlanningResourceMutation(runtime, {
    mutationId: "late",
    operation: "record_create",
    label: "Late",
    send: () => late.promise,
    lookup: async () => ({ receipt: null }),
  });
  runtime.dispose();
  late.resolve({
    receipt: { mutation_id: "late", action: "record_create", change_cursor: 6 },
  });
  assert.equal((await pending).mutation_id, "late");
  assert.equal(planningResourceOperations(runtime).length, 0);
});

test("a definite resource rejection is not converted into an uncertain write", async () => {
  const runtime = emptyRuntime();
  const failure = Object.assign(new Error("Revision changed"), {
    code: "planning.revision_conflict",
  });
  let lookups = 0;
  await assert.rejects(
    executePlanningResourceMutation(runtime, {
      mutationId: "rejected",
      operation: "budget_update",
      label: "Budget",
      send: async () => {
        throw failure;
      },
      lookup: async () => {
        lookups += 1;
        return { receipt: null };
      },
    }),
    (error) => error === failure,
  );
  assert.equal(lookups, 0);
  assert.equal(planningResourceOperations(runtime).length, 0);
  runtime.dispose();
});

test("event drag shifts only the actual schedule and preserves its duration", async () => {
  const runtime = emptyRuntime();
  const item = planningTestItem({
    kind: "event",
    task_status: null,
    schedule: { ...schedule, end_date: "2026-10-05" },
  });
  const result = await shiftPlanningSchedule(
    runtime,
    item,
    "2026-10-03",
    "2026-10-04",
    "Asia/Hong_Kong",
  );
  assert.deepEqual(result, {
    kind: "all_day",
    start_date: "2026-10-03",
    end_date: "2026-10-06",
  });
  assert.equal(item.task_date, null);
  assert.equal(
    item.schedule?.kind === "all_day" && item.schedule.start_date,
    "2026-10-02",
  );
  runtime.dispose();
});

test("view preferences persist only safe view flags by workspace, not calendar or accounting content", () => {
  const prior = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  const saved = new Map<string, string>();
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: {
      getItem: (key: string) => saved.get(key) ?? null,
      setItem: (key: string, value: string) => saved.set(key, value),
    },
  });
  try {
    writePlanningViewPreferences("personal-a", {
      view: "month",
      showCompleted: true,
      showUnscheduled: false,
    });
    assert.deepEqual(readPlanningViewPreferences("personal-a"), {
      view: "month",
      showCompleted: true,
      showUnscheduled: false,
    });
    assert.equal(readPlanningViewPreferences("personal-b").view, "month");
    assert.deepEqual(
      Object.keys(
        JSON.parse(saved.get("yichen.planning.view:personal-a") ?? "{}"),
      ),
      ["view", "showCompleted", "showUnscheduled"],
    );
    saved.set("yichen.planning.view:bad", "{broken");
    assert.equal(readPlanningViewPreferences("bad").view, "month");
  } finally {
    if (prior !== undefined)
      Object.defineProperty(globalThis, "localStorage", prior);
    else Reflect.deleteProperty(globalThis, "localStorage");
  }
});
