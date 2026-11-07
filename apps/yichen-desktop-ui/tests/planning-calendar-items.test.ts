import assert from "node:assert/strict";
import test from "node:test";
import { planningEntriesByDate } from "../src/modules/planning/calendar/items.js";
import { planningTestSummary } from "./planning-fixtures.js";

test("events occupy an exclusive date span and tasks map exactly to their optional task date", () => {
  const records = [
    planningTestSummary({
      item_id: "event",
      kind: "event",
      task_status: null,
      schedule: {
        kind: "all_day",
        start_date: "2026-10-01",
        end_date: "2026-10-03",
      },
    }),
    planningTestSummary({ item_id: "task", task_date: "2026-10-03" }),
    planningTestSummary({ item_id: "undated", task_date: null }),
  ];
  const entries = planningEntriesByDate(
    records,
    ["2026-10-01", "2026-10-02", "2026-10-03"],
    "Asia/Hong_Kong",
  );
  assert.deepEqual(
    entries.get("2026-10-01")?.map((entry) => entry.item.item_id),
    ["event"],
  );
  assert.deepEqual(
    entries.get("2026-10-02")?.map((entry) => entry.item.item_id),
    ["event"],
  );
  assert.deepEqual(
    entries.get("2026-10-03")?.map((entry) => entry.item.item_id),
    ["task"],
  );
  assert.equal(entries.get("2026-10-03")?.[0]?.timeLabel, "待办");
});

test("timed overnight entries respect display zone and exclusive midnight endings", () => {
  const item = planningTestSummary({
    kind: "event",
    task_status: null,
    schedule: {
      kind: "timed",
      start_unix_ms: Date.parse("2026-10-01T15:30:00Z"),
      end_unix_ms: Date.parse("2026-10-02T16:00:00Z"),
      time_zone: "UTC",
    },
  });
  const entries = planningEntriesByDate(
    [item],
    ["2026-10-01", "2026-10-02", "2026-10-03"],
    "Asia/Hong_Kong",
  );
  assert.equal(entries.get("2026-10-01")?.[0]?.timeLabel, "23:30 起");
  assert.equal(entries.get("2026-10-02")?.[0]?.timeLabel, "持续");
  assert.equal(entries.get("2026-10-03")?.length, 0);
});

test("dated parent tasks and dated leaves both map to calendar without creating a time span", () => {
  const entries = planningEntriesByDate(
    [
      planningTestSummary({
        item_id: "parent",
        task_date: "2026-10-01",
        task_has_children: true,
        task_status: "in_progress",
      }),
      planningTestSummary({
        item_id: "leaf",
        parent_task_id: "parent",
        task_date: "2026-10-01",
      }),
    ],
    ["2026-10-01"],
    "UTC",
  );
  assert.equal(entries.get("2026-10-01")?.length, 2);
  assert.deepEqual(
    new Set(entries.get("2026-10-01")?.map((value) => value.item.item_id)),
    new Set(["parent", "leaf"]),
  );
});
