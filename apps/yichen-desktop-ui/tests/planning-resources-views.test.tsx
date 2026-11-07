import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import { createPlanningRuntime } from "../src/modules/planning/api.js";
import { PlanningCalendarView } from "../src/modules/planning/calendar/calendar-view.js";
import { planningVisibleRange } from "../src/modules/planning/calendar/dates.js";
import { PlanningConversionFields } from "../src/modules/planning/finance-fields.js";
import { PlanningEditor } from "../src/modules/planning/planning-editor.js";
import { PlanningFinanceEditor } from "../src/modules/planning/planning-finance-editor.js";
import {
  PlanningPage,
  planningIsCurrentEditorTarget,
} from "../src/modules/planning/planning-page.js";
import { PlanningSettings } from "../src/modules/planning/planning-settings.js";
import { PlanningSidebarFinanceCapture } from "../src/modules/planning/planning-sidebar-extras.js";
import { planningTestSummary } from "./planning-fixtures.js";

function quietRuntime() {
  return createPlanningRuntime({
    scopeKey: "test:resources:views",
    invoke: async () => {
      throw new Error("Render must not invoke the native service");
    },
  });
}

test("incoming open commands deduplicate only the editor that is still open, never a closed historical target", () => {
  const target = { finance: { kind: "record" as const } };
  const open = { type: "finance" as const, target: target.finance };
  assert.equal(
    planningIsCurrentEditorTarget(target, null, open, "2026-10-02"),
    true,
  );
  assert.equal(
    planningIsCurrentEditorTarget(target, null, null, "2026-10-02"),
    false,
  );
  assert.equal(
    planningIsCurrentEditorTarget(
      { finance: { kind: "record", amount: "2" } },
      null,
      open,
      "2026-10-02",
    ),
    false,
    "new capture contents need normal draft-protection navigation",
  );
  for (const metadata of [{ title: "Lunch" }, { category: "Food" }]) {
    assert.equal(
      planningIsCurrentEditorTarget(
        { finance: { kind: "record", ...metadata } },
        null,
        open,
        "2026-10-02",
      ),
      false,
      "new capture metadata needs normal draft-protection navigation",
    );
  }
  assert.equal(
    planningIsCurrentEditorTarget(
      target,
      { itemId: "task-1" },
      null,
      "2026-10-02",
    ),
    false,
    "a historical matching finance command cannot bypass another editor",
  );
  assert.equal(
    planningIsCurrentEditorTarget(
      { finance: { kind: "record", entityId: "r-1", date: "2026-10-03" } },
      null,
      { type: "finance", target: { kind: "record", entityId: "r-1" } },
      "2026-10-02",
    ),
    true,
    "reopening the same stored entity must preserve its current draft",
  );
  assert.equal(
    planningIsCurrentEditorTarget(
      { kind: "task" },
      { kind: "task", date: "2026-10-02" },
      null,
      "2026-10-02",
    ),
    true,
  );
  assert.equal(
    planningIsCurrentEditorTarget({ kind: "task" }, null, null, "2026-10-02"),
    false,
  );
  assert.equal(
    planningIsCurrentEditorTarget(
      { kind: "task", parentTaskId: "parent-b" },
      { kind: "task", date: "2026-10-02", parentTaskId: "parent-a" },
      null,
      "2026-10-02",
    ),
    false,
    "a different parent cannot reuse a child-creation draft",
  );
});

test("new task opens a centered tree modal with distinct body, notes and optional date only", () => {
  const runtime = quietRuntime();
  const markup = renderToStaticMarkup(
    <PlanningEditor
      runtime={runtime}
      target={{ kind: "task", date: "2026-10-02" }}
      date="2026-10-02"
      timeZone="Asia/Hong_Kong"
      onClose={() => {}}
      onSaved={() => {}}
    />,
  );
  assert.ok(!markup.includes("planning-editor--inline"));
  assert.ok(markup.includes("planning-task-tree-dialog"));
  assert.ok(markup.includes("完整任务层级"));
  assert.ok(markup.includes("任务内容<textarea"));
  assert.match(markup, /<textarea[^>]*aria-label="任务内容"/);
  assert.ok(markup.includes("备注<textarea"));
  assert.match(markup, /<textarea[^>]*aria-label="任务备注"/);
  const deadline = markup.match(
    /<input\b[^>]*aria-label="预期截止日期"[^>]*>/,
  )?.[0];
  assert.ok(deadline, "the task deadline must have its own accessible date field");
  assert.match(deadline, /type="date"/);
  assert.doesNotMatch(deadline, /\srequired(?:\s|=|\/?>)/);
  assert.ok(!markup.includes("时间安排"));
  assert.ok(!markup.includes('type="time"'));
  assert.ok(!markup.includes('type="datetime-local"'));
  assert.ok(!markup.includes("预计分钟"));
  assert.ok(!markup.includes("更多"));
  assert.ok(!markup.includes("重复"));
  assert.ok(!markup.includes("task_status"));
  runtime.dispose();
});

test("manual conversion controls have no automatic currency or rate placeholder", () => {
  const callbacks = {
    onEnabled: () => {},
    onCurrency: () => {},
    onAmount: () => {},
  };
  const disabled = renderToStaticMarkup(
    <PlanningConversionFields
      enabled={false}
      currency=""
      amount=""
      {...callbacks}
    />,
  );
  assert.ok(disabled.includes("手动换算"));
  assert.ok(!disabled.includes("换算后金额"));
  const enabled = renderToStaticMarkup(
    <PlanningConversionFields
      enabled
      currency="USD"
      amount="12.50"
      {...callbacks}
    />,
  );
  assert.ok(enabled.includes('value="USD"'));
  assert.ok(enabled.includes('value="12.50"'));
  assert.ok(enabled.includes("换算后金额"));
  assert.ok(!enabled.includes("汇率"));
});

test("finance quick capture promotes supplied amount, currency, direction, title, and category", () => {
  const runtime = quietRuntime();
  const markup = renderToStaticMarkup(
    <PlanningFinanceEditor
      runtime={runtime}
      target={{
        kind: "record",
        amount: "18.60",
        currency: "HKD",
        direction: "income",
        title: "Lunch",
        category: "Food",
      }}
      date="2026-10-02"
      timeZone="Asia/Hong_Kong"
      onClose={() => {}}
      onSaved={() => {}}
    />,
  );
  assert.ok(markup.includes('value="18.60"'));
  assert.ok(markup.includes('value="HKD"'));
  assert.ok(markup.includes('value="Lunch"'));
  assert.ok(markup.includes('value="Food"'));
  assert.ok(markup.includes('aria-pressed="true">收入'));
  assert.ok(markup.includes("更多"));
  assert.ok(!markup.includes("换算后金额"));
  assert.ok(markup.includes('aria-label="金额"'));
  runtime.dispose();
});

test("new income and expense title and category are basic optional fields, not advanced fields", () => {
  const runtime = quietRuntime();
  const markup = renderToStaticMarkup(
    <PlanningFinanceEditor
      runtime={runtime}
      target={{ kind: "record" }}
      date="2026-10-02"
      timeZone="Asia/Hong_Kong"
      onClose={() => {}}
      onSaved={() => {}}
    />,
  );
  const advancedIndex = markup.indexOf('<details class="planning-advanced"');
  assert.ok(advancedIndex > 0);
  const basic = markup.slice(0, advancedIndex);
  const advanced = markup.slice(advancedIndex, markup.indexOf("</details>"));
  const title = basic.match(/标题<input([^>]*)>/)?.[1];
  const category = basic.match(/分类<input([^>]*)>/)?.[1];
  assert.ok(title !== undefined, "title must be outside the closed More panel");
  assert.ok(
    category !== undefined,
    "category must be outside the closed More panel",
  );
  assert.ok(!title.includes("required"));
  assert.ok(!category.includes("required"));
  assert.ok(!advanced.includes("标题<input"));
  assert.ok(!advanced.includes("分类<input"));
  assert.ok(!advanced.startsWith('<details class="planning-advanced" open'));
  runtime.dispose();
});

test("sidebar quick finance capture shows optional title and category before currency details", () => {
  const runtime = quietRuntime();
  const markup = renderToStaticMarkup(
    <PlanningSidebarFinanceCapture
      runtime={runtime}
      timeZone="Asia/Hong_Kong"
      onOpen={() => {}}
    />,
  );
  const title = markup.match(
    /<input([^>]*aria-label="快速记账标题"[^>]*)>/,
  )?.[1];
  const category = markup.match(
    /<input([^>]*aria-label="快速记账分类"[^>]*)>/,
  )?.[1];
  assert.ok(title !== undefined);
  assert.ok(category !== undefined);
  assert.ok(!title.includes("required"));
  assert.ok(!category.includes("required"));
  assert.ok(markup.includes('aria-label="快速记账金额"'));
  assert.equal((markup.match(/<details /g) ?? []).length, 1);
  runtime.dispose();
});

test("recurring event occurrence exposes skipped state and cannot be dragged as an active event", () => {
  const item = planningTestSummary({
    kind: "event",
    title: "Skipped conference",
    task_status: null,
    schedule: {
      kind: "all_day",
      start_date: "2026-10-02",
      end_date: "2026-10-03",
    },
  });
  const markup = renderToStaticMarkup(
    <PlanningCalendarView
      range={planningVisibleRange("2026-10-02", "day")}
      view="day"
      anchor="2026-10-02"
      today="2026-10-02"
      timeZone="UTC"
      items={[item]}
      selectedDate="2026-10-02"
      occurrenceStates={new Map([[item.item_id, "skipped"]])}
      onSelectDate={() => {}}
      onSelectItem={() => {}}
      onCreate={() => {}}
      onReschedule={() => {}}
      dayFooter={() => <span>HKD -10.00</span>}
    />,
  );
  assert.ok(markup.includes("已跳过"));
  assert.ok(markup.includes("is-skipped"));
  assert.ok(markup.includes('draggable="false"'));
  assert.ok(markup.includes("HKD -10.00"));
});

test("finance navigation remains independent and planning has no popup reminder page or create entry", () => {
  const runtime = quietRuntime();
  const finance = renderToStaticMarkup(
    <PlanningPage
      runtime={runtime}
      initialTarget={{ view: "finance", financeSection: "budgets" }}
      initialDate="2026-10-02"
      timeZone="UTC"
    />,
  );
  const calendar = renderToStaticMarkup(
    <PlanningPage
      runtime={runtime}
      initialDate="2026-10-02"
      initialView="week"
      timeZone="UTC"
    />,
  );
  assert.ok(finance.includes('aria-label="收支与预算"'));
  assert.ok(finance.includes('aria-pressed="true">预算'));
  assert.ok(calendar.includes("planning-calendar--week"));
  assert.ok(!calendar.includes("闹铃"));
  assert.ok(!calendar.includes(">提醒</button>"));
  assert.ok(!calendar.includes("planning-reminder"));
  const agenda = renderToStaticMarkup(
    <PlanningPage
      runtime={runtime}
      initialTarget={{ view: "plans" }}
      initialDate="2026-10-02"
      initialView="week"
      timeZone="UTC"
    />,
  );
  assert.ok(agenda.includes('aria-label="日期计划"'));
  assert.ok(!agenda.includes("planning-calendar--week"));
  runtime.dispose();
});

test("settings are compact view and default-currency controls with no network exchange options", () => {
  const runtime = quietRuntime();
  const markup = renderToStaticMarkup(
    <PlanningSettings
      runtime={runtime}
      preferences={{
        view: "week",
        showCompleted: false,
        showUnscheduled: false,
      }}
      onPreferencesChange={() => {}}
    />,
  );
  assert.ok(markup.includes("默认币种"));
  assert.ok(markup.includes("无日期任务"));
  assert.ok(!markup.includes("汇率"));
  runtime.dispose();
});
