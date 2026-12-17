import assert from "node:assert/strict";
import test from "node:test";

import { contentIndexTargetKey } from "../src/components/resources/resource-content-index-model.js";
import {
  actOnContentOriginal,
  observeResourceContentTasks,
  readContentQueueReceipt,
} from "../src/platform/resource-content-index-runtime.js";

const first = { entry_id: "entry-a", resource_id: 12, item_id: "a" };
const second = { ...first, item_id: "b" };
const missing = { entry_id: "entry-b", resource_id: 13, item_id: "c" };
const run_ref = `resource-content:${"a".repeat(64)}`;
const execution_ref = `task:${"1".repeat(64)}`;
const queued = (target: typeof first, run = run_ref) => ({
  ...target,
  run_ref: run,
  phase: "queued",
  execution_ref: null,
});
const group = { ...queued(first), kind: "content", item_ids: ["a", "b"] };

test("native registration accounts for the exact selected items with a single run per package", () => {
  const rows = {
    queued: [queued(first), queued(second)],
    packages: [group],
    skipped: [
      {
        ...missing,
        execution_ref: null,
        error_code: "resource.content_index.already_published",
      },
    ],
  };
  assert.deepEqual(readContentQueueReceipt(rows, [first, second, missing]), {
    queued: 2,
    skipped: 1,
    packages: 1,
  });
  assert.throws(() =>
    readContentQueueReceipt(
      { ...rows, queued: [queued(first), queued(first)] },
      [first, second, missing],
    ),
  );
  assert.throws(() =>
    readContentQueueReceipt(
      { ...rows, packages: [{ ...group, item_ids: ["a"] }] },
      [first, second, missing],
    ),
  );
  assert.throws(() =>
    readContentQueueReceipt(
      { ...rows, packages: [{ ...group, resource_id: 8 }] },
      [first, second, missing],
    ),
  );
  assert.throws(() =>
    readContentQueueReceipt(
      { ...rows, packages: [{ ...group, execution_ref }] },
      [first, second, missing],
    ),
  );
});

test("native task rows distinguish dispatch, settlement and a missing or mismatched receipt", () => {
  const historical = {
    ...group,
    execution_ref,
    phase: "settled",
    acknowledged: true,
    report_ref: "terminal-report-fixture",
    received_item_ids: ["a", "b"],
    tool_loan_released: false,
  };
  const observations = observeResourceContentTasks([
    historical,
    { ...group, item_ids: ["a"], phase: "submitting" },
    { ...group, item_ids: ["a"], phase: "settled" },
  ]);
  assert.equal(
    observations[contentIndexTargetKey(first)]?.phase,
    "unconfirmed",
  );
  assert.equal(observations[contentIndexTargetKey(first)]?.executionRef, null);
  assert.equal(observations[contentIndexTargetKey(second)]?.phase, "delivered");
  assert.equal(
    observations[contentIndexTargetKey(second)]?.executionRef,
    execution_ref,
  );
  assert.equal(
    observations[contentIndexTargetKey(second)]?.loanReleased,
    false,
  );
  const dispatch = observeResourceContentTasks([
    historical,
    { ...group, phase: "submitting" },
  ]);
  assert.equal(dispatch[contentIndexTargetKey(second)]?.phase, "dispatching");
  assert.equal(dispatch[contentIndexTargetKey(second)]?.executionRef, null);
});

test("historical originals stay separately actionable without replacing the latest attempt", () => {
  const liveRun = `resource-content:${"b".repeat(64)}`;
  const oldRun = `resource-content:${"c".repeat(64)}`;
  const old = {
    ...group,
    run_ref: oldRun,
    item_ids: ["removed-item"],
    execution_ref: null,
    phase: "historical_unconfirmed",
    fresh_attempt_acknowledged: false,
  };
  const live = {
    ...group,
    run_ref: liveRun,
    item_ids: ["a"],
    execution_ref,
    phase: "unconfirmed",
    can_reconcile: true,
  };
  const latest = { ...group, item_ids: ["a"], phase: "queued" };
  const observed = observeResourceContentTasks([old, live, latest]);
  assert.equal(
    observed[contentIndexTargetKey(first)]?.phase,
    "waiting_dispatch",
  );
  assert.deepEqual(observed[contentIndexTargetKey(first)]?.originals, [
    {
      kind: "history",
      runRef: oldRun,
      entryId: "entry-a",
      resourceId: 12,
      executionRef: null,
    },
    {
      kind: "reconcile",
      runRef: liveRun,
      entryId: "entry-a",
      resourceId: 12,
      executionRef: execution_ref,
    },
  ]);
  const finished = observeResourceContentTasks([
    { ...old, fresh_attempt_acknowledged: true },
    { ...live, can_reconcile: false },
    latest,
  ]);
  assert.equal(finished[contentIndexTargetKey(first)]?.originals, undefined);
});

test("original actions are bound to the original receipt and never dispatch a new attempt", async () => {
  const bind = {
    runRef: run_ref,
    entryId: first.entry_id,
    resourceId: first.resource_id,
  };
  const exact = {
    run_ref,
    entry_id: first.entry_id,
    resource_id: first.resource_id,
  };
  await actOnContentOriginal(
    { ...bind, kind: "reconcile", executionRef: execution_ref },
    async (command, args) => {
      assert.equal(command, "reconcile");
      assert.deepEqual(args, { ...exact, execution_ref });
      return { ...exact, execution_ref, phase: "settling" };
    },
  );
  await actOnContentOriginal(
    { ...bind, kind: "history", executionRef: null },
    async (command, args) => {
      assert.equal(command, "acknowledge_history");
      assert.deepEqual(args, {
        ...exact,
        confirm_original_outcome_unknown: true,
      });
      return {
        ...exact,
        execution_ref: null,
        phase: "historical_unconfirmed",
        fresh_attempt_acknowledged: true,
      };
    },
  );
  await assert.rejects(
    actOnContentOriginal(
      { ...bind, kind: "reconcile", executionRef: execution_ref },
      async () => ({
        ...exact,
        execution_ref: `task:${"2".repeat(64)}`,
        phase: "settling",
      }),
    ),
  );
});
