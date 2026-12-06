import assert from "node:assert/strict";
import test from "node:test";

import {
  beichenTaskText,
  exitPreparationErrorText,
  exitPreparationIsTerminal,
  requiresShutdownConfirmation,
  shutdownActivityDetails,
  systemActivityReadErrors,
  workbenchTaskText,
} from "../src/core/exit-view.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import { idleSystemActivity } from "./system-activity-fixture.js";

test("running services without unfinished tasks exit without confirmation", () => {
  const activity = idleSystemActivity();
  assert.deepEqual(systemActivityReadErrors(activity), []);
  assert.equal(requiresShutdownConfirmation(activity), false);
  assert.deepEqual(shutdownActivityDetails(activity), []);
  assert.equal(beichenTaskText(activity), "无未完成任务");
  assert.equal(workbenchTaskText(activity), "无未完成任务");
  activity.beichen_running = false;
  activity.workbench_running = false;
  assert.equal(requiresShutdownConfirmation(activity), false);
});

test("service availability alone never becomes task activity", () => {
  const activity = idleSystemActivity();
  activity.beichen_running = null;
  activity.workbench_running = null;
  assert.equal(requiresShutdownConfirmation(activity), false);
  assert.deepEqual(systemActivityReadErrors(activity), []);
});

test("real execution and waiting tasks are separately described", () => {
  const activity = idleSystemActivity();
  activity.beichen_active_requests = 1;
  activity.beichen_pending_requests = 2;
  activity.workbench_tasks = {
    queued: 3,
    active: 2,
    waiting: 1,
    cancelling: 1,
    finalizing: 1,
  };
  assert.equal(requiresShutdownConfirmation(activity), true);
  assert.equal(beichenTaskText(activity), "处理中 1，排队 2");
  assert.equal(
    workbenchTaskText(activity),
    "执行中 2，排队 3，待回复 1，取消中 1，收尾 1",
  );
  assert.equal(shutdownActivityDetails(activity).length, 2);
});

test("queued and waiting tasks are unfinished even when nothing is currently executing", () => {
  for (const state of [
    "queued",
    "waiting",
    "cancelling",
    "finalizing",
  ] as const) {
    const activity = idleSystemActivity();
    activity.workbench_tasks![state] = 1;
    assert.equal(requiresShutdownConfirmation(activity), true, state);
  }
  const activity = idleSystemActivity();
  activity.beichen_pending_requests = 1;
  assert.equal(requiresShutdownConfirmation(activity), true);
});

test("bounded activity reports a lower bound rather than claiming a complete count", () => {
  const activity = idleSystemActivity();
  activity.workbench_tasks!.active = 200;
  activity.workbench_tasks_has_more = true;
  assert.equal(requiresShutdownConfirmation(activity), true);
  assert.match(workbenchTaskText(activity), /至少 200 项未完成/);
});

test("failed reads produce source errors rather than an invented task confirmation", () => {
  const activity = idleSystemActivity();
  activity.workbench_tasks = null;
  activity.errors = [
    { source: "llm_workbench", code: "system_activity.workbench_busy" },
  ];
  assert.equal(requiresShutdownConfirmation(activity), false);
  assert.equal(systemActivityReadErrors(activity).length, 1);
  assert.match(
    systemActivityReadErrors(activity)[0]!,
    /LLM 工作台.*system_activity.workbench_busy/,
  );
  assert.equal(workbenchTaskText(activity), "任务状态未取得");
});

test("exit read failures name the specific source and preserve the running application", () => {
  assert.match(
    exitPreparationErrorText(
      new DesktopRuntimeError("system_activity.workbench_timeout", "trace"),
    ),
    /LLM 工作台.*超时，未中止工作台任务.*程序尚未退出/,
  );
  assert.match(
    exitPreparationErrorText(
      new DesktopRuntimeError("system_activity.beichen_queue_busy", "trace"),
    ),
    /北辰中枢.*对话队列正在更新/,
  );
  assert.match(
    exitPreparationErrorText(
      new DesktopRuntimeError("system_activity.worker_failed", "trace"),
    ),
    /采集过程异常/,
  );
});

test("pending network shutdown is not reported as a completed exit or restored connection", () => {
  assert.equal(
    exitPreparationErrorText(
      new DesktopRuntimeError("interconnect.background_shutdown_pending", "trace"),
    ),
    "已进入退出收尾，连接准入已关闭，易辰未恢复运行。请等当前操作结束后重新退出（interconnect.background_shutdown_pending）。",
  );
});

test("a damaged uncached repair helper points to the same-build installer without exiting", () => {
  assert.match(
    exitPreparationErrorText(new DesktopRuntimeError("maintenance.repair.use_same_build_installer", "trace")),
    /当前构建对应的安装包.*易辰尚未退出/u,
  );
});

test("maintenance activity refusals leave the desktop running and explain what to do", () => {
  for (const [code, message] of [
    ["maintenance.update.activity_in_progress", /等任务结束.*易辰尚未退出/u],
    ["maintenance.update.activity_unavailable", /无法确认任务已结束.*易辰尚未退出.*重试/u],
  ] as const) {
    const error = new DesktopRuntimeError(code, "trace");
    assert.equal(exitPreparationIsTerminal(error), false);
    assert.match(exitPreparationErrorText(error), message);
  }
});

test("pending native file exit does not report completion or restored work", () => {
  assert.equal(
    exitPreparationErrorText(
      new DesktopRuntimeError("local_files.native_exit_pending", "trace"),
    ),
    "已进入退出收尾，连接准入已关闭，易辰未恢复运行。请等当前操作结束后重新退出（local_files.native_exit_pending）。",
  );
});

test("native terminal metadata survives an otherwise ambiguous exit error", () => {
  const error = new DesktopRuntimeError("desktop.exit_worker_failed", "trace", {
    category: "dependency_unavailable", retryability: "after_condition",
    safe_params: { terminal_shutdown_started: true },
  });
  assert.equal(exitPreparationIsTerminal(error), true);
  assert.match(exitPreparationErrorText(error), /连接准入已关闭.*未恢复运行/);
  assert.equal(exitPreparationIsTerminal(new DesktopRuntimeError("desktop.exit_worker_failed", "trace")), false);
  assert.equal(exitPreparationIsTerminal(new DesktopRuntimeError("system_activity.workbench_busy", "trace")), false);
  assert.equal(exitPreparationIsTerminal(new Error("local_files.native_exit_pending")), false);
});

test("invalid counts or absent timestamps block preparation without claiming idle", () => {
  for (const count of [
    null,
    -1,
    Number.NaN,
    Number.POSITIVE_INFINITY,
    1.5,
    0x100000000,
  ]) {
    const activity = idleSystemActivity();
    activity.beichen_active_requests = count;
    assert.match(
      systemActivityReadErrors(activity).join("；"),
      /北辰中枢未返回有效/,
    );
    assert.equal(beichenTaskText(activity), "任务状态未取得");
  }
  const activity = idleSystemActivity();
  activity.observed_at_unix_ms = Number.NaN;
  assert.match(systemActivityReadErrors(activity).join("；"), /采样时间/);
});
