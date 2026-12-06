import type {
  SystemActivityReadError,
  SystemActivitySnapshot,
  WorkbenchTaskActivityCounts,
} from "../../../../.tmp/yichen-contracts/index.js";
import { DesktopRuntimeError } from "../platform/ipc-client.js";

export const maintenanceActivityInProgressText =
  "还有未完成的任务。请等任务结束后再打开维护窗口，易辰尚未退出。";

function knownCount(value: number | null | undefined): value is number {
  return (
    typeof value === "number" &&
    Number.isSafeInteger(value) &&
    value >= 0 &&
    value <= 0xffffffff
  );
}

export function workbenchTaskCount(
  tasks: WorkbenchTaskActivityCounts | null,
): number {
  if (tasks === null) return 0;
  return (
    tasks.queued +
    tasks.active +
    tasks.waiting +
    tasks.cancelling +
    tasks.finalizing
  );
}

export function activityReadErrorText(error: SystemActivityReadError): string {
  const source = error.source === "beichen" ? "北辰中枢" : "LLM 工作台";
  const reasons: Readonly<Record<string, string>> = {
    "system_activity.beichen_profile_busy": "运行状态正在更新，请重试",
    "system_activity.beichen_queue_busy": "对话队列正在更新，请重试",
    "system_activity.beichen_queue_unavailable": "无法访问对话队列",
    "system_activity.beichen_queue_count_overflow": "队列数量超出有效范围",
    "system_activity.workbench_busy": "工作台正在处理其他请求，请重试",
    "system_activity.workbench_unavailable": "无法访问工作台运行状态",
    "system_activity.workbench_not_ready": "工作台尚未就绪",
    "system_activity.workbench_timeout": "任务状态读取超时，未中止工作台任务",
    "system_activity.workbench_disconnected": "工作台连接已断开",
    "system_activity.workbench_request_failed": "工作台拒绝了状态读取请求",
    "system_activity.workbench_protocol_failed": "工作台状态响应不符合通讯协议",
    "system_activity.workbench_response_invalid":
      "工作台返回的任务数据不完整或无效",
  };
  const reason = reasons[error.code];
  return `${source}任务状态读取失败${reason === undefined ? "" : `：${reason}`}（${error.code}）`;
}

export function exitPreparationIsTerminal(error: unknown): boolean {
  return error instanceof DesktopRuntimeError && (
    error.safeParams?.terminal_shutdown_started === true ||
    error.code === "interconnect.background_shutdown_pending" ||
    error.code === "local_files.native_exit_pending"
  );
}

export function exitPreparationErrorText(error: unknown): string {
  if (exitPreparationIsTerminal(error) && error instanceof DesktopRuntimeError) {
    return `已进入退出收尾，连接准入已关闭，易辰未恢复运行。请等当前操作结束后重新退出（${error.code}）。`;
  }
  if (error instanceof Error && error.message === "notebook.unsaved_original_source") {
    return "笔记本中还有未保存的原文件修改。请先保存或放弃修改，再退出；原文件尚未被自动改写。";
  }
  if (error instanceof Error && error.message === "desktop.personal_modules_unsettled") {
    return "笔记、歌单或组件的保存尚未完成，已阻止退出。请检查内容提示后重试。";
  }
  if (error instanceof Error && error.message.startsWith("multimedia.")) {
    return "多媒体尚未完成当前操作，已保留播放现场并阻止退出。请查看模块提示后重试。";
  }
  if (error instanceof DesktopRuntimeError) {
    if (error.code === "maintenance.update.dependency_job_running") {
      return "依赖补全仍在运行。请等它结束后再打开维护窗口，易辰尚未退出。";
    }
    if (error.code === "maintenance.update.activity_in_progress") {
      return maintenanceActivityInProgressText;
    }
    if (error.code === "maintenance.update.activity_unavailable") {
      return "无法确认任务已结束，未打开维护窗口。易辰尚未退出，请稍后重试。";
    }
    if (error.code === "maintenance.update.offer_changed" || error.code === "maintenance.update.scope_mismatch") {
      return "本次版本检查已失效，请重新检查。易辰尚未退出。";
    }
    if (error.code === "maintenance.repair.use_same_build_installer") {
      return "缺少可验证的修复程序。请使用当前构建对应的安装包修复，易辰尚未退出。";
    }
    if (error.code.startsWith("maintenance.update.independent_helper_")) {
      return `未能启动独立维护窗口（${error.code}），易辰尚未退出。`;
    }
    if (
      error.code === "desktop.exit_plan_invalid" ||
      error.code === "desktop.exit_plan_required"
    ) {
      return "退出计划已失效，请重新确认";
    }
    if (error.code === "desktop.exit_worker_failed") {
      return "连接退出准备异常，程序尚未退出，请重新确认。";
    }
    if (error.code === "system_activity.worker_failed") {
      return "任务状态采集过程异常，请重试；程序尚未退出。";
    }
    if (error.code.startsWith("system_activity.")) {
      return `${activityReadErrorText({ source: error.code.startsWith("system_activity.beichen_") ? "beichen" : "llm_workbench", code: error.code })}；程序尚未退出。`;
    }
    return `未能读取退出任务状态（${error.code}），请重试；程序尚未退出。`;
  }
  return "未能取得退出任务状态，请重试；程序尚未退出。";
}

export function systemActivityReadErrors(
  activity: SystemActivitySnapshot,
): string[] {
  const errors = activity.errors.map(activityReadErrorText);
  if (
    !Number.isSafeInteger(activity.observed_at_unix_ms) ||
    activity.observed_at_unix_ms < 0
  ) {
    errors.push("任务活动缺少有效的采样时间，请重新读取");
  }
  if (
    ![
      activity.beichen_active_requests,
      activity.beichen_pending_requests,
    ].every(knownCount) &&
    !activity.errors.some((error) => error.source === "beichen")
  ) {
    errors.push("北辰中枢未返回有效的任务数量，请重新读取");
  }
  if (
    (activity.workbench_tasks === null ||
      ![
        activity.workbench_tasks.queued,
        activity.workbench_tasks.active,
        activity.workbench_tasks.waiting,
        activity.workbench_tasks.cancelling,
        activity.workbench_tasks.finalizing,
      ].every(knownCount)) &&
    !activity.errors.some((error) => error.source === "llm_workbench")
  ) {
    errors.push("LLM 工作台未返回有效的任务数量，请重新读取");
  }
  return errors;
}

export function requiresShutdownConfirmation(
  activity: SystemActivitySnapshot,
): boolean {
  return (
    [activity.beichen_active_requests, activity.beichen_pending_requests].some(
      (value) => knownCount(value) && value > 0,
    ) ||
    workbenchTaskCount(activity.workbench_tasks) > 0 ||
    activity.workbench_tasks_has_more
  );
}

export function beichenTaskText(activity: SystemActivitySnapshot): string {
  if (
    !knownCount(activity.beichen_active_requests) ||
    !knownCount(activity.beichen_pending_requests)
  )
    return "任务状态未取得";
  if (
    activity.beichen_active_requests + activity.beichen_pending_requests ===
    0
  )
    return "无未完成任务";
  return `处理中 ${activity.beichen_active_requests}，排队 ${activity.beichen_pending_requests}`;
}

export function workbenchTaskText(activity: SystemActivitySnapshot): string {
  const tasks = activity.workbench_tasks;
  if (tasks === null) return "任务状态未取得";
  const total = workbenchTaskCount(tasks);
  if (total === 0 && !activity.workbench_tasks_has_more) return "无未完成任务";
  const counts = [
    ["执行中", tasks.active],
    ["排队", tasks.queued],
    ["待回复", tasks.waiting],
    ["取消中", tasks.cancelling],
    ["收尾", tasks.finalizing],
  ] as const;
  const detail = counts
    .filter(([, count]) => count > 0)
    .map(([label, count]) => `${label} ${count}`)
    .join("，");
  return activity.workbench_tasks_has_more
    ? `至少 ${total} 项未完成（本次已读取：${detail}）`
    : detail;
}

export function shutdownActivityDetails(
  activity: SystemActivitySnapshot,
): string[] {
  const details: string[] = [];
  if (
    (activity.beichen_active_requests ?? 0) +
      (activity.beichen_pending_requests ?? 0) >
    0
  ) {
    details.push(`北辰中枢：${beichenTaskText(activity)}`);
  }
  if (
    workbenchTaskCount(activity.workbench_tasks) > 0 ||
    activity.workbench_tasks_has_more
  ) {
    details.push(
      `LLM 工作台：${workbenchTaskText(activity)}；退出会终止未完成任务及队列`,
    );
  }
  return details;
}
