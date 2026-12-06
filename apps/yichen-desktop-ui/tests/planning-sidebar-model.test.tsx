import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import { createPlanningRuntime } from "../src/modules/planning/api.js";
import { PlanningSidebar } from "../src/modules/planning/planning-sidebar.js";
import { planningAmountRatio } from "../src/modules/planning/planning-sidebar-finance.js";
import {
  planningSidebarDays,
  readPlanningSidebarDays,
  writePlanningSidebarDays,
} from "../src/modules/planning/sidebar-preferences.js";
import { planningNextDayBoundary } from "../src/modules/planning/use-planning-today.js";

test("sidebar prioritizes today, tasks, budgets, then future plans without empty dates", () => {
  const runtime = createPlanningRuntime({
    scopeKey: "sidebar:render",
    invoke: async () => {
      throw new Error("SSR must not call the host");
    },
  });
  const html = renderToStaticMarkup(
    <PlanningSidebar
      runtime={runtime}
      timeZone="Asia/Hong_Kong"
      onOpen={() => {}}
    />,
  );
  assert.match(
    html,
    /<section class="sidebar-surface planning-sidebar" aria-label="计划">/,
  );
  const order = [
    'aria-label="今日计划"',
    'aria-label="任务"',
    'aria-label="预算"',
    'aria-label="未来计划"',
  ].map((label) => html.indexOf(label));
  assert.ok(order.every((index) => index >= 0));
  assert.deepEqual(
    order,
    [...order].sort((a, b) => a - b),
  );
  assert.match(html, /aria-label="未来计划天数"[^>]*value="5"/);
  assert.equal(
    (html.match(/class="planning-sidebar-future-day"/g) ?? []).length,
    0,
  );
  assert.doesNotMatch(html, /闹铃|弹窗提醒|下一条提醒|钱包余额/);
  runtime.dispose();
});

test("sidebar horizon validates bounds and stores only scope-specific preferences", () => {
  const values = new Map<string, string>();
  const previous = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: {
      getItem: (key: string) => values.get(key) ?? null,
      setItem: (key: string, value: string) => values.set(key, value),
    },
  });
  try {
    assert.equal(readPlanningSidebarDays("alice"), 5);
    writePlanningSidebarDays("alice", 12);
    assert.equal(readPlanningSidebarDays("alice"), 12);
    assert.equal(readPlanningSidebarDays("bob"), 5);
    for (const invalid of [
      0,
      -1,
      91,
      1.5,
      Number.NaN,
      Number.POSITIVE_INFINITY,
    ])
      assert.equal(planningSidebarDays(invalid), 5);
    assert.equal(planningSidebarDays(90), 90);
    assert.deepEqual(
      [...values.keys()],
      ["yichen.planning.sidebar-days:alice"],
    );
  } finally {
    if (previous) Object.defineProperty(globalThis, "localStorage", previous);
    else Reflect.deleteProperty(globalThis, "localStorage");
  }
});

test("visual money ratios preserve decimal precision without floating-point accounting", () => {
  assert.equal(planningAmountRatio("25.0000", "100"), 25);
  assert.equal(planningAmountRatio("0.0001", "0.0004"), 25);
  assert.equal(
    planningAmountRatio("999999999999999999.0001", "1999999999999999998.0002"),
    50,
  );
  assert.equal(planningAmountRatio("110", "100"), 100);
  assert.equal(planningAmountRatio("0", "0"), 0);
  assert.equal(planningAmountRatio("3", "0"), 100);
  assert.equal(planningAmountRatio("bad", "100"), 0);
});

test("today advances once at the local midnight including DST days", () => {
  for (const [now, zone, expected] of [
    ["2026-10-02T12:00:00Z", "Asia/Hong_Kong", "2026-10-02T16:00:00Z"],
    ["2026-03-08T06:00:00Z", "America/New_York", "2026-03-09T04:00:00Z"],
    ["2026-11-01T05:00:00Z", "America/New_York", "2026-11-02T05:00:00Z"],
  ] as const)
    assert.equal(
      planningNextDayBoundary(Date.parse(now), zone),
      Date.parse(expected),
    );
});
