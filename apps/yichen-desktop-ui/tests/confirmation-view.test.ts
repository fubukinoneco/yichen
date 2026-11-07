import assert from "node:assert/strict";
import test from "node:test";

import type { DesktopExitPlan } from "../../../.tmp/yichen-contracts/index.js";
import { exitConfirmationView } from "../src/core/confirmation-view.js";
import { idleSystemActivity } from "./system-activity-fixture.js";

function plan(): DesktopExitPlan {
  return {
    confirmation: {
      plan_id: "a".repeat(32),
      plan_version: 1,
      target_type: "desktop.application",
      target_id: "yichen-desktop",
      expected_revision: null,
    },
    created_at_unix_ms: 100,
    expires_at_unix_ms: 200,
    activity: idleSystemActivity(),
  };
}

test("exit confirmation preserves the backend plan target and version", () => {
  const view = exitConfirmationView(plan());
  assert.equal(view.risk, "routine");
  assert.equal(view.binding.plan_version, 1);
  assert.equal(view.binding.target_type, "desktop.application");
  assert.equal(view.binding.target_id, "yichen-desktop");
  assert.deepEqual(view.details, []);
});

test("unfinished workbench tasks describe the concrete interrupted work", () => {
  const candidate = plan();
  candidate.activity.workbench_tasks!.active = 2;
  const view = exitConfirmationView(candidate);
  assert.equal(view.risk, "destructive");
  assert.deepEqual(view.details, [
    "LLM 工作台：执行中 2；退出会终止未完成任务及队列",
  ]);
  assert.equal(view.confirmLabel, "退出易辰");
});

test("conversation work is warned about without inventing permanent loss", () => {
  const candidate = plan();
  candidate.activity.beichen_active_requests = 1;
  candidate.activity.beichen_pending_requests = 2;
  const view = exitConfirmationView(candidate);
  assert.equal(view.risk, "consequential");
  assert.deepEqual(view.details, ["北辰中枢：处理中 1，排队 2"]);
  assert.doesNotMatch(view.summary, /数据库|未知|远程会话/);
});
