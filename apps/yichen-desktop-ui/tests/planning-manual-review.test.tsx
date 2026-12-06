import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import type { PlanningFinanceFilter, PlanningFinanceProjectionResult } from "../../../.tmp/yichen-contracts/index.js";
import { planningAnalysisCanSend } from "../src/ai/planning-analysis-submission.js";
import { createPlanningRuntime, PLANNING_COMMANDS } from "../src/modules/planning/api.js";
import { PlanningCalendarView } from "../src/modules/planning/calendar/calendar-view.js";
import { createPlanningLunarFormatter, planningLunarDateLabel, planningVisibleRange } from "../src/modules/planning/calendar/dates.js";
import { planningCalendarProjection } from "../src/modules/planning/calendar/occurrences.js";
import { PLANNING_FINANCE_UNFILTERED, planningFinanceAmountRangeValid, planningFinanceAnalysisText, planningFinanceChartData, planningFinanceRange, planningFinanceRangeDraft } from "../src/modules/planning/finance-projection-model.js";
import { PlanningArchivePanel } from "../src/modules/planning/planning-archive-panel.js";
import { PlanningCategoryField } from "../src/modules/planning/planning-category-field.js";
import { planningDefaultNewKind } from "../src/modules/planning/planning-page.js";
import { planningTaskChildren, planningTaskTreeRows } from "../src/modules/planning/planning-task-tree-editor.js";
import { preparePlanningItemAction, preparePlanningSubmission } from "../src/modules/planning/submission.js";
import { planningDraftFromItem } from "../src/modules/planning/draft.js";
import { planningErrorMessage } from "../src/modules/planning/errors.js";
import { planningTestItem, planningTestMutation } from "./planning-fixtures.js";

const filter: PlanningFinanceFilter = { ...PLANNING_FINANCE_UNFILTERED, range: { start_date: "2026-10-01", end_date: "2026-11-01", time_zone: "Asia/Hong_Kong" } };
function projection(): PlanningFinanceProjectionResult {
  return { filter, records: { records: [], next_cursor: "page-2", change_cursor: 9 }, budgets: { budgets: [], next_cursor: null, change_cursor: 9 },
    totals: [{ currency: "CNY", income: "1.0000", expense: "9007199254740993.0123", net: "-9007199254740992.0123" }, { currency: "USD", income: "5.00", expense: "2.00", net: "3.00" }],
    days: [{ date: "2026-10-11", record_count: 120, totals: [{ currency: "USD", income: "5.00", expense: "2.00", net: "3.00" }] }],
    categories: [{ category: "Food", record_count: 120, totals: [{ currency: "USD", income: "5.00", expense: "2.00", net: "3.00" }] }],
    budget_totals: [{ currency: "CNY", budget_count: 2, total_limits: "100.00" }],
    budget_categories: [{ category: null, currency: "CNY", budget_count: 2, total_limits: "100.00" }],
    budget_periods: [{ date: "2026-10-01", currency: "CNY", budget_count: 2, total_limits: "100.00" }],
    record_count: 120, budget_count: 2, change_cursor: 9 };
}
function quietRuntime() { return createPlanningRuntime({ scopeKey: "manual-review", invoke: async () => { throw new Error("SSR must not invoke native or model"); } }); }

test("financial ranges use natural month, inclusive UI end and explicit multi-month/year/custom modes", () => {
  const draft = planningFinanceRangeDraft("2026-10-11");
  assert.equal(draft.mode, "month");
  assert.deepEqual(planningFinanceRange(draft, "2026-10-11", "UTC"), { start_date: "2026-10-01", end_date: "2026-11-01", time_zone: "UTC" });
  assert.deepEqual(planningFinanceRange({ ...draft, mode: "months", startMonth: "2026-12", endMonth: "2027-02" }, "2026-10-11", "UTC"), { start_date: "2026-12-01", end_date: "2027-03-01", time_zone: "UTC" });
  assert.deepEqual(planningFinanceRange({ ...draft, mode: "year", year: "2024" }, "2026-10-11", "UTC"), { start_date: "2024-01-01", end_date: "2025-01-01", time_zone: "UTC" });
  const custom = planningFinanceRangeDraft("2026-10-11", { startDate: "2024-02-29", endDate: "2024-02-29" });
  assert.deepEqual(planningFinanceRange(custom, "2026-10-11", "UTC"), { start_date: "2024-02-29", end_date: "2024-03-01", time_zone: "UTC" });
  assert.equal(planningFinanceRange({ ...draft, mode: "months", endMonth: "2026-00" }, "2026-10-11", "UTC"), null);
  assert.equal(planningFinanceAmountRangeValid("9007199254740993.0123", "9007199254740993.0122"), false);
  assert.equal(planningFinanceAmountRangeValid("0", "9007199254740993.0123"), true);
  assert.equal(planningFinanceAmountRangeValid("1e4", ""), false);
});

test("analysis snapshot uses complete aggregates, exact strings, currencies and explicit paging without raw entries", () => {
  const source = projection();
  const text = planningFinanceAnalysisText(source, filter);
  assert.ok(text);
  const snapshot = JSON.parse(text.slice(text.indexOf("{")));
  assert.equal(snapshot.record_count, 120);
  assert.equal(snapshot.totals[0].expense, "9007199254740993.0123");
  assert.equal(snapshot.visible_page.records, 0);
  assert.equal(snapshot.visible_page.records_has_more, true);
  assert.equal(snapshot.visible_page.raw_entries_included, false);
  assert.ok(!text.includes('"notes"'));
  assert.ok(!text.includes("北辰中枢"));
  assert.equal(snapshot.budget_totals[0].total_limits, "100.00");
  assert.ok(!text.includes('"total_remaining"'));
  assert.equal(planningFinanceAnalysisText({ ...source, records: { ...source.records, change_cursor: 8 } }, filter), null);
  assert.equal(planningFinanceAnalysisText(source, { ...filter, category: "Other" }), null);
  const truncated = { ...source, categories: Array.from({ length: 105 }, (_, index) => ({ category: `C${index}`, record_count: 1, totals: [] })) };
  const limited = planningFinanceAnalysisText(truncated, filter)!;
  const groups = JSON.parse(limited.slice(limited.indexOf("{"))).categories;
  assert.equal(groups.groups.length, 100); assert.equal(groups.total_group_count, 105); assert.equal(groups.omitted_group_count, 5);
  assert.equal(planningFinanceAnalysisText({ ...source, categories: Array.from({ length: 100 }, () => ({ category: "x".repeat(400), record_count: 1, totals: [] })) }, filter), null);
});

test("all chart modes consume the same backend aggregates with a single selected currency", () => {
  const source = projection();
  assert.deepEqual(planningFinanceChartData(source, "records", "pie", "USD"), { labels: ["Food"], series: [{ label: "支出", amounts: ["2.00"] }] });
  assert.deepEqual(planningFinanceChartData(source, "records", "bar", "USD").series.map((value) => value.amounts), [["2.00"], ["5.00"]]);
  assert.deepEqual(planningFinanceChartData(source, "records", "line", "USD").labels, ["2026-10-11"]);
  assert.deepEqual(planningFinanceChartData(source, "budgets", "line", "CNY"), { labels: ["2026-10-01"], series: [{ label: "预算额度", amounts: ["100.00"] }] });
  assert.deepEqual(planningFinanceChartData(source, "budgets", "pie", "USD").labels, []);
});

test("complete task tree keeps parent structure and body/notes/date CAS through typed mutation routes", async () => {
  const root = planningTestItem({ item_id: "root", task_has_children: true });
  const child = planningTestItem({ item_id: "child", parent_task_id: "root", body: "Content distinct from notes", notes: "Private note" });
  const grandchild = planningTestItem({ item_id: "grandchild", parent_task_id: "child" });
  const hierarchy = planningTaskChildren([root, child, grandchild]);
  assert.deepEqual(hierarchy.get(null)?.map((value) => value.item_id), ["root"]);
  assert.deepEqual(hierarchy.get("root")?.map((value) => value.item_id), ["child"]);
  assert.deepEqual(hierarchy.get("child")?.map((value) => value.item_id), ["grandchild"]);
  const calls: Array<{ protocol: string; request: unknown }> = [];
  const runtime = createPlanningRuntime({ scopeKey: "tree", invoke: async <Request, Response>(_tauri: string, protocol: string, request: Request): Promise<Response> => {
    calls.push({ protocol, request });
    if (protocol === "planning.task.tree.get") return { root_task_id: "root", items: [root, child, grandchild], task_progress: [], change_cursor: 1 } as Response;
    return planningTestMutation((request as { mutation_id: string }).mutation_id, 2, protocol === "planning.item.delete" ? "item_delete" : "task_update") as Response;
  } });
  const tree = await runtime.taskTreeGet({ task_id: "grandchild" });
  assert.equal(tree.items.length, 3);
  const save = await preparePlanningSubmission(runtime, planningDraftFromItem(child, "2026-10-11", "UTC"), child);
  await save.send();
  const submitted = calls.at(-1)!.request as Record<string, unknown>;
  assert.equal(submitted.body, child.body); assert.equal(submitted.notes, child.notes); assert.equal(submitted.task_date, null);
  assert.deepEqual(submitted.precondition, { target_type: "planning.item", target_id: "child", expected_revision: 1 });
  await preparePlanningItemAction(runtime, { ...root, effectively_archived: true, archived_at_unix_ms: 2000 }, "delete").send();
  assert.equal(calls.at(-1)?.protocol, "planning.item.delete");
  runtime.dispose();
});

test("5000-deep task tree traversal preserves every node and parent without recursive DOM or hidden-node disposal", () => {
  const items = Array.from({ length: 5000 }, (_, index) => planningTestItem({ item_id: `task-${index}`,
    parent_task_id: index === 0 ? null : `task-${index - 1}`, task_has_children: index < 4999 }));
  const open = planningTaskTreeRows(items, "task-0", () => true, [{ key: "new-child", parentId: "task-4999" }]);
  assert.equal(open.length, 5001); assert.equal(open[4999]?.depth, 4999);
  assert.equal(open[4999]?.parentId, "task-4998"); assert.equal(open[5000]?.depth, 5000);
  assert.equal(open[5000]?.parentId, "task-4999"); assert.ok(open.every(row => row.visible));
  const closed = planningTaskTreeRows(items, "task-0", () => false);
  assert.equal(closed.length, 5000); assert.equal(closed[0]?.visible, true);
  assert.ok(closed.slice(1).every(row => !row.visible));
  assert.deepEqual(closed.map(row => row.item?.item_id), items.map(item => item.item_id));
  const source = readFileSync(resolve("apps/yichen-desktop-ui/src/modules/planning/planning-task-tree-editor.tsx"), "utf8");
  assert.ok(source.includes("rows.map(row => <TaskNode")); assert.ok(source.includes("hidden={!visible}"));
  assert.ok(source.includes("Math.min(depth, 8) * 12")); assert.ok(source.includes('role="treeitem" aria-level={depth + 1}'));
  assert.match(planningErrorMessage({ code: "planning.request_invalid", safeParams: { field: "task_tree.maximum_items" } }), /5000.*未返回残缺/);
  assert.match(planningErrorMessage({ code: "planning.request_invalid", safeParams: { field: "range.maximum_days" } }), /3660.*缩小/);
});

test("archive has only schedule/task tabs and recurrence history uses occurrence deletion, not series mutation", () => {
  const runtime = quietRuntime();
  const markup = renderToStaticMarkup(<PlanningArchivePanel runtime={runtime} today="2026-10-11" timeZone="UTC" onSelect={() => {}} />);
  assert.ok(markup.includes('aria-label="归档类型"')); assert.ok(markup.includes(">日程</button>")); assert.ok(markup.includes(">任务</button>"));
  assert.ok(markup.includes("重复日程历史"));
  const source = readFileSync(resolve("apps/yichen-desktop-ui/src/modules/planning/planning-archive-panel.tsx"), "utf8");
  assert.ok(source.includes('archive: "archived"')); assert.ok(source.includes('action: "delete"')); assert.ok(!source.includes("recurrenceSet(")); assert.ok(!source.includes("recurrenceState("));
  assert.ok(source.includes("整支子任务"));
  const schedule = { kind: "all_day" as const, start_date: "2026-10-01", end_date: "2026-10-02" };
  const occurrence = { occurrence_id: "history", series_id: "series", item_id: "event", title: "History", kind: "event" as const, original_schedule: schedule, schedule, status: "archived" as const, revision: 1 };
  assert.equal(planningCalendarProjection([], [], [occurrence, { ...occurrence, status: "deleted" }], true, "all").length, 0);
  runtime.dispose();
});

test("defaults follow page context while lunar labels use supported Intl Chinese calendar only", () => {
  assert.equal(planningDefaultNewKind("calendar"), "event"); assert.equal(planningDefaultNewKind("tasks"), "task");
  assert.equal(planningDefaultNewKind("finance", "records"), "record"); assert.equal(planningDefaultNewKind("finance", "budgets"), "budget");
  const unsupported = createPlanningLunarFormatter(() => new Intl.DateTimeFormat("zh-CN", { calendar: "gregory" }));
  assert.equal(unsupported("2026-10-11"), null);
  const chinese = new Intl.DateTimeFormat("zh-CN", { calendar: "chinese", month: "long", day: "numeric", timeZone: "UTC" });
  if (chinese.resolvedOptions().calendar === "chinese") {
    assert.equal(planningLunarDateLabel("2026-02-17"), "正月1日");
    const current = createPlanningDateFormatterForTest();
    assert.ok(current.calendar === "chinese" || planningLunarDateLabel("2026-10-11") === null);
  }
  const html = renderToStaticMarkup(<PlanningCalendarView range={planningVisibleRange("2026-10-11", "month")} view="month" anchor="2026-10-11" today="2026-10-11" selectedDate="2026-10-11" timeZone="Asia/Hong_Kong" items={[]} onSelectDate={() => {}} onSelectItem={() => {}} onCreate={() => {}} />);
  assert.ok(html.includes("2026/10/11")); assert.ok(html.includes("planning-day-lunar")); assert.ok(html.includes("is-today")); assert.ok(!html.includes("planning-today-mark"));
});
function createPlanningDateFormatterForTest() { return new Intl.DateTimeFormat(undefined, { calendar: "chinese", timeZone: Intl.DateTimeFormat().resolvedOptions().timeZone }).resolvedOptions(); }

test("free category input has bounded metadata completion without a forced enum or finance body reads", () => {
  const runtime = quietRuntime();
  const html = renderToStaticMarkup(<PlanningCategoryField runtime={runtime} value="New arbitrary category" onChange={() => {}} />);
  assert.ok(html.includes('value="New arbitrary category"')); assert.ok(html.includes("<datalist")); assert.ok(!html.includes("<select"));
  assert.ok(!Object.keys(PLANNING_COMMANDS).some((value) => /purchase/i.test(value)));
  runtime.dispose();
});

test("planning analysis is normal personal-only, rejects busy/interaction, and reuses user-message/output pipeline without screen/page/role context", () => {
  const ready = { personalReady: true, sameIdentity: true, conversationMode: "normal", submissionInFlight: false, activeRequestId: null, pendingRequestIds: [], pendingInteraction: null };
  assert.equal(planningAnalysisCanSend(ready), true);
  for (const blocked of [{ personalReady: false }, { sameIdentity: false }, { conversationMode: "repair" }, { submissionInFlight: true }, { activeRequestId: "other" }, { pendingRequestIds: ["other"] }, { pendingInteraction: { kind: "input" } }, { pendingInteraction: { kind: "confirmation" } }]) assert.equal(planningAnalysisCanSend({ ...ready, ...blocked }), false);
  const source = readFileSync(resolve("apps/yichen-desktop-ui/src/app/use-app-controller.ts"), "utf8");
  const entryStart = source.indexOf("async function sendPlanningAnalysis(");
  const submitStart = source.indexOf("async function submitAiMessage(");
  const submitEnd = source.indexOf("async function respondAiInteraction(", submitStart);
  assert.ok(entryStart >= 0 && submitStart > entryStart && submitEnd > submitStart);
  const entry = source.slice(entryStart, submitStart);
  const submit = source.slice(submitStart, submitEnd);
  assert.ok(entry.includes('submitAiMessage(text, [], activityContext, false, false, "planning_analysis")'));
  assert.ok(!entry.includes("respondInteraction(")); assert.ok(!entry.includes("serverRuntime"));
  assert.ok(submit.includes('let visionEnabled = intent !== "planning_analysis"'));
  assert.ok(submit.includes('richMediaEnabled && intent !== "planning_analysis"'));
  assert.match(submit, /if \(intent === "planning_analysis" && \(conversationMode !== "normal" \|\| pendingInteraction !== null\)\) return false;/u);
  assert.match(submit, /const initialSession = state\.aiFloating\.activeSessionId;[\s\S]*?let sessionId = initialSession;/u);
  assert.match(submit, /if \(sessionId === null\) \{\s*if \(repairMode\) sessionId = DESKTOP_CONVERSATION_SESSION_ID;\s*else \{/u);
  assert.match(submit, /target: \{ kind: "beichen" \}[\s\S]*?await nativeConversationDirectory\.mutate\(operation\)/u);
  assert.match(submit, /summary\.session\.authority !== "native" \|\| summary\.session\.source_workspace_id !== workspaceId/u);
  assert.ok(submit.includes("sessionId = summary.session.conversation_id;"));
  assert.match(submit, /type: "ai\.request_started",[\s\S]*?\bsessionId,[\s\S]*?await beichenRuntime\.send\(\s*requestId,\s*sessionId,/u);
});
