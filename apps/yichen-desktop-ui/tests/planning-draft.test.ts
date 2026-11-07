import assert from "node:assert/strict";
import test from "node:test";
import type { PlanningLocalTimeResolveResult } from "../../../.tmp/yichen-contracts/index.js";
import { createPlanningRuntime } from "../src/modules/planning/api.js";
import {
  createPlanningDraft,
  PlanningTimeResolutionRequired,
  planningDraftFromItem,
  planningScheduleFromDraft,
} from "../src/modules/planning/draft.js";
import {
  preparePlanningItemAction,
  preparePlanningSubmission,
} from "../src/modules/planning/submission.js";
import { planningTestItem, planningTestMutation } from "./planning-fixtures.js";

test("unchanged timed schedule preserves exact seconds/milliseconds and full notes", async () => {
  let calls = 0;
  const runtime = createPlanningRuntime({
    scopeKey: "local:a",
    invoke: async () => {
      calls += 1;
      throw new Error("Should not resolve unchanged wall time");
    },
  });
  const item = planningTestItem({
    kind: "event",
    task_status: null,
    notes: "完整备注".repeat(100),
    schedule: {
      kind: "timed",
      start_unix_ms: Date.parse("2026-10-01T01:01:11.456Z"),
      end_unix_ms: Date.parse("2026-10-01T02:03:33.987Z"),
      time_zone: "Asia/Hong_Kong",
    },
  });
  const draft = planningDraftFromItem(item, "2026-10-01", "UTC");
  assert.equal(draft.notes, item.notes);
  assert.equal(draft.startTime, "09:01");
  assert.deepEqual(
    await planningScheduleFromDraft(
      runtime,
      { ...draft, title: "Updated title" },
      item,
    ),
    item.schedule,
  );
  assert.equal(calls, 0);
  runtime.dispose();
});

test("inclusive all-day editing becomes exclusive native dates, without a timezone conversion", async () => {
  const runtime = createPlanningRuntime({
    scopeKey: "local:a",
    invoke: async () => {
      throw new Error("Should not resolve all-day dates");
    },
  });
  const draft = {
    ...createPlanningDraft("event", "2026-10-01", "Asia/Hong_Kong"),
    endDate: "2026-10-03",
  };
  assert.deepEqual(await planningScheduleFromDraft(runtime, draft, null), {
    kind: "all_day",
    start_date: "2026-10-01",
    end_date: "2026-10-04",
  });
  await assert.rejects(
    planningScheduleFromDraft(
      runtime,
      { ...draft, endDate: "2026-09-29" },
      null,
    ),
  );
  runtime.dispose();
});

test("native resolver explicitly handles DST ambiguity, gaps and pre-1970 instants", async () => {
  const responses: PlanningLocalTimeResolveResult[] = [
    {
      status: "ambiguous",
      candidates: [
        { unix_ms: 1000, offset_seconds: -14400 },
        { unix_ms: 3601000, offset_seconds: -18000 },
      ],
    },
    {
      status: "ambiguous",
      candidates: [
        { unix_ms: 1000, offset_seconds: -14400 },
        { unix_ms: 3601000, offset_seconds: -18000 },
      ],
    },
    {
      status: "unique",
      candidate: { unix_ms: 7201000, offset_seconds: -18000 },
    },
    { status: "nonexistent" },
    { status: "unique", candidate: { unix_ms: -10000, offset_seconds: 0 } },
    { status: "unique", candidate: { unix_ms: -5000, offset_seconds: 0 } },
  ];
  const calls: unknown[] = [];
  const runtime = createPlanningRuntime({
    scopeKey: "local:a",
    invoke: async <Request, Response>(
      tauri: string,
      protocol: string,
      request: Request,
    ): Promise<Response> => {
      assert.equal(tauri, "planning_local_time_resolve");
      assert.equal(protocol, "planning.local_time.resolve");
      calls.push(request);
      const result = responses.shift();
      assert.ok(result);
      return result as Response;
    },
  });
  const draft = {
    ...createPlanningDraft("event", "2026-11-01", "America/New_York"),
    scheduleMode: "timed" as const,
    startTime: "01:30",
    endTime: "02:30",
  };
  await assert.rejects(
    planningScheduleFromDraft(runtime, draft, null),
    (failure: unknown) =>
      failure instanceof PlanningTimeResolutionRequired &&
      failure.field === "start" &&
      failure.candidates.length === 2,
  );
  const schedule = await planningScheduleFromDraft(
    runtime,
    { ...draft, startChoiceMs: 3601000 },
    null,
  );
  assert.deepEqual(schedule, {
    kind: "timed",
    start_unix_ms: 3601000,
    end_unix_ms: 7201000,
    time_zone: "America/New_York",
  });
  await assert.rejects(
    planningScheduleFromDraft(runtime, draft, null),
    (failure: unknown) =>
      failure instanceof Error &&
      "code" in failure &&
      failure.code === "planning.time_nonexistent",
  );
  assert.deepEqual(
    await planningScheduleFromDraft(
      runtime,
      { ...draft, timeZone: "UTC" },
      null,
    ),
    {
      kind: "timed",
      start_unix_ms: -10000,
      end_unix_ms: -5000,
      time_zone: "UTC",
    },
  );
  assert.deepEqual(calls[0], {
    local_date_time: "2026-11-01T01:30",
    time_zone: "America/New_York",
  });
  runtime.dispose();
});

test("task edit carries parent and optional date without writing derived completion or schedule", async () => {
  let request: unknown;
  const runtime = createPlanningRuntime({
    scopeKey: "local:a",
    invoke: async <Request, Response>(
      _tauri: string,
      protocol: string,
      payload: Request,
    ): Promise<Response> => {
      assert.equal(protocol, "planning.task.update");
      request = payload;
      const mutationId = (payload as { mutation_id: string }).mutation_id;
      return planningTestMutation(mutationId, 2, "task_update") as Response;
    },
  });
  const item = planningTestItem({
    task_status: "completed",
    completed_at_unix_ms: 1100,
    revision: 3,
    parent_task_id: "parent-1",
    task_date: "2026-10-02",
  });
  const draft = planningDraftFromItem(item, "2026-10-01", "UTC");
  const attempt = await preparePlanningSubmission(
    runtime,
    { ...draft, title: "Edited without reopening" },
    item,
  );
  await attempt.send();
  assert.deepEqual(request, {
    mutation_id: attempt.mutationId,
    title: "Edited without reopening",
    body: item.body,
    notes: item.notes,
    parent_task_id: "parent-1",
    task_date: "2026-10-02",
    precondition: {
      target_type: "planning.item",
      target_id: item.item_id,
      expected_revision: 3,
    },
  });
  runtime.dispose();
});

test("task dates never resolve instants and only structural leaves can check or uncheck completion", async () => {
  const calls: unknown[] = [];
  const runtime = createPlanningRuntime({
    scopeKey: "local:a",
    invoke: async <Request, Response>(
      _tauri: string,
      protocol: string,
      payload: Request,
    ): Promise<Response> => {
      assert.equal(protocol, "planning.task.complete");
      calls.push(payload);
      return planningTestMutation(
        (payload as { mutation_id: string }).mutation_id,
        2,
        "task_complete",
      ) as Response;
    },
  });
  const draft = {
    ...createPlanningDraft("task", "2026-10-01", "UTC"),
    taskDate: "2026-10-02",
  };
  assert.equal(await planningScheduleFromDraft(runtime, draft, null), null);
  assert.equal(calls.length, 0);
  const item = planningTestItem();
  await preparePlanningItemAction(runtime, item, "complete").send();
  await preparePlanningItemAction(
    runtime,
    { ...item, task_status: "completed" },
    "reopen",
  ).send();
  assert.deepEqual(
    calls.map((value) => (value as { completed: boolean }).completed),
    [true, false],
  );
  assert.throws(() =>
    preparePlanningItemAction(
      runtime,
      { ...item, task_has_children: true },
      "complete",
    ),
  );
  assert.throws(() =>
    preparePlanningItemAction(
      runtime,
      { ...item, effectively_archived: true },
      "reopen",
    ),
  );
  runtime.dispose();
});
