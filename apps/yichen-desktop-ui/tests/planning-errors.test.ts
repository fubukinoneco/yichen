import assert from "node:assert/strict";
import test from "node:test";
import { createPlanningRuntime } from "../src/modules/planning/api.js";
import {
  executePlanningMutation,
  isPlanningDefiniteRejection,
  planningErrorMessage,
} from "../src/modules/planning/errors.js";
import { planningPendingOperations } from "../src/modules/planning/pending-operations.js";

for (const [code, message] of [
  ["planning.reference_not_found", "关联任务不存在"],
  ["planning.reference_archived", "关联任务已归档"],
  ["planning.item_kind_mismatch", "记录类型与操作不匹配"],
] as const) {
  test(`${code} remains a definite rejection without a category or receipt lookup`, async () => {
    const failure = Object.assign(new Error(code), { code });
    assert.equal(isPlanningDefiniteRejection(failure), true);
    assert.equal(planningErrorMessage(failure), `${message} [${code}]`);
    const calls: string[] = [];
    const runtime = createPlanningRuntime({
      scopeKey: "local:reference-errors",
      invoke: async (_tauri, protocol) => {
        calls.push(protocol);
        throw failure;
      },
    });
    const request = {
      mutation_id: "reference-error-1",
      title: "未提交的子任务标题",
      body: "仍保留的完整正文",
      notes: "仍保留的完整备注",
      parent_task_id: "parent-task",
      task_date: null,
    };
    await assert.rejects(
      executePlanningMutation(runtime, request.mutation_id, "task_create", () =>
        runtime.taskCreate(request),
      ),
      (error: unknown) => error === failure,
    );
    assert.deepEqual(calls, ["planning.task.create"]);
    assert.equal(planningPendingOperations(runtime).length, 0);
    assert.equal(request.title, "未提交的子任务标题");
    assert.equal(request.body, "仍保留的完整正文");
    assert.equal(request.notes, "仍保留的完整备注");
    runtime.dispose();
  });
}
