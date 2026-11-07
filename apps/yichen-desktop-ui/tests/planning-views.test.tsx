import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import { createPlanningRuntime } from "../src/modules/planning/api.js";
import { PlanningCalendarView } from "../src/modules/planning/calendar/calendar-view.js";
import { planningVisibleRange } from "../src/modules/planning/calendar/dates.js";
import { PlanningAgendaView } from "../src/modules/planning/planning-agenda.js";
import {
  PlanningPage,
  planningCalendarFilters,
} from "../src/modules/planning/planning-page.js";
import { PlanningSidebar } from "../src/modules/planning/planning-sidebar.js";
import { planningTestSummary } from "./planning-fixtures.js";

test("date agenda shows only events and shows an empty state only when complete", () => {
  const runtime = createPlanningRuntime({
    scopeKey: "local:agenda",
    invoke: async () => {
      throw new Error("SSR only");
    },
  });
  const range = planningVisibleRange("2026-10-01", "week");
  const render = (
    items: ReturnType<typeof planningTestSummary>[],
    contentResolved: boolean,
  ) =>
    renderToStaticMarkup(
      <PlanningAgendaView
        runtime={runtime}
        range={range}
        timeZone="UTC"
        items={items}
        contentResolved={contentResolved}
        onSelect={() => {}}
        onCreate={() => {}}
        resolveItemId={(itemId) => itemId}
      />,
    );
  const markup = render(
    [
      planningTestSummary({
        kind: "event",
        title: "Shared event",
        task_status: null,
        schedule: {
          kind: "all_day",
          start_date: "2026-10-01",
          end_date: "2026-10-02",
        },
      }),
      planningTestSummary({
        item_id: "same-day-task",
        title: "Hidden task",
        task_date: "2026-10-01",
      }),
      planningTestSummary({
        item_id: "other-day-task",
        task_date: "2026-10-02",
      }),
    ],
    true,
  );
  assert.equal((markup.match(/class="planning-agenda-day"/g) ?? []).length, 1);
  assert.ok(markup.includes('aria-label="2026-10-01 计划"'));
  assert.ok(!markup.includes('aria-label="2026-10-02 计划"'));
  assert.ok(!markup.includes('aria-label="2026-10-03 计划"'));
  assert.ok(markup.includes("Shared event"));
  assert.ok(!markup.includes("Hidden task"));
  const empty = render([], true);
  assert.ok(!empty.includes('class="planning-agenda-day"'));
  assert.ok(empty.includes("暂无安排"));
  assert.ok(!render([], false).includes("暂无安排"));
  runtime.dispose();
});

test("plans query cannot inherit a calendar task-only filter or task completion state", () => {
  for (const kind of ["all", "event", "task"] as const) {
    for (const showCompleted of [false, true]) {
      const filters = planningCalendarFilters("plans", kind, showCompleted);
      assert.deepEqual(filters.kinds, ["event"]);
      assert.deepEqual(filters.task_statuses, []);
      assert.equal(filters.undated_only, false);
    }
  }
  assert.deepEqual(planningCalendarFilters("calendar", "task", false).kinds, [
    "task",
  ]);
  assert.deepEqual(
    planningCalendarFilters("calendar", "all", false).task_statuses,
    ["todo", "in_progress"],
  );
});

test("calendar renders dated tasks and their completion without losing long titles", () => {
  const title = "需要保留全文的中文任务标题".repeat(6);
  const markup = renderToStaticMarkup(
    <PlanningCalendarView
      range={planningVisibleRange("2026-10-01", "day")}
      view="day"
      anchor="2026-10-01"
      today="2026-10-01"
      timeZone="UTC"
      items={[
        planningTestSummary({
          title,
          task_date: "2026-10-01",
          task_status: "completed",
          completed_at_unix_ms: 2000,
        }),
      ]}
      selectedDate="2026-10-01"
      onSelectDate={() => {}}
      onSelectItem={() => {}}
      onCreate={() => {}}
    />,
  );
  assert.ok(markup.includes(title));
  assert.ok(markup.includes("is-complete"));
  assert.ok(!markup.includes("截止"));
});

test("planning main defaults to a real month, sidebar opens full editors, and SSR never issues host commands", () => {
  let calls = 0;
  const runtime = createPlanningRuntime({
    scopeKey: "local:a",
    invoke: async () => {
      calls += 1;
      throw new Error("SSR should not read native state");
    },
  });
  const page = renderToStaticMarkup(
    <PlanningPage runtime={runtime} initialDate="2026-10-01" timeZone="UTC" />,
  );
  const sidebar = renderToStaticMarkup(
    <PlanningSidebar runtime={runtime} timeZone="UTC" onOpen={() => {}} />,
  );
  assert.ok(page.includes("planning-calendar--month"));
  assert.ok(page.includes('aria-label="计划视图"'));
  assert.ok(page.includes('aria-pressed="true"'));
  assert.ok(!sidebar.includes("planning-calendar--week"));
  assert.ok(!sidebar.includes("新任务标题"));
  assert.ok(sidebar.includes("新任务"));
  assert.ok(sidebar.includes("总览分析"));
  assert.ok(sidebar.includes("归档"));
  assert.equal(calls, 0);
  assert.ok(page.includes("预算"));
  assert.ok(!page.includes("闹铃"));
  assert.ok(!page.includes(">提醒</button>"));
  assert.ok(!page.includes("planning-reminder"));
  assert.ok(sidebar.includes("记一笔"));
  assert.ok(sidebar.includes("预算"));
  runtime.dispose();
});

test("sidebar navigation target can open task view or a bounded day instead of only a generic page", () => {
  const runtime = createPlanningRuntime({
    scopeKey: "local:a",
    invoke: async () => {
      throw new Error("SSR only");
    },
  });
  const tasks = renderToStaticMarkup(
    <PlanningPage
      runtime={runtime}
      initialTarget={{ view: "tasks" }}
      timeZone="UTC"
    />,
  );
  assert.ok(tasks.includes('aria-label="任务"'));
  assert.ok(!tasks.includes("planning-calendar--week"));
  const day = renderToStaticMarkup(
    <PlanningPage
      runtime={runtime}
      initialTarget={{ date: "2026-10-01" }}
      timeZone="UTC"
    />,
  );
  assert.ok(day.includes("planning-calendar--day"));
  runtime.dispose();
});
