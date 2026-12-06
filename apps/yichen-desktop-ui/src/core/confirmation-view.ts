import type {
  ConfirmationBinding,
  ConfirmationRisk,
  DesktopExitPlan,
} from "../../../../.tmp/yichen-contracts/index.js";
import {
  requiresShutdownConfirmation,
  shutdownActivityDetails,
  workbenchTaskCount,
} from "./exit-view.js";

export type ConfirmationViewModel = Readonly<{
  binding: ConfirmationBinding;
  risk: ConfirmationRisk;
  title: string;
  summary: string;
  details: ReadonlyArray<string>;
  confirmLabel: string;
  cancelLabel: string;
}>;

export function exitConfirmationView(
  plan: DesktopExitPlan,
  maintenance?: "upgrade" | "repair",
): ConfirmationViewModel {
  const risk: ConfirmationRisk =
    workbenchTaskCount(plan.activity.workbench_tasks) > 0 ||
    plan.activity.workbench_tasks_has_more
      ? "destructive"
      : requiresShutdownConfirmation(plan.activity)
        ? "consequential"
        : "routine";
  const summary = requiresShutdownConfirmation(plan.activity)
    ? "以下任务尚未完成，退出将中断处理。"
    : "当前没有未完成任务。";
  const operation = maintenance === "repair" ? "修复" : "升级";
  return {
    binding: plan.confirmation,
    risk,
    title: "确认退出易辰",
    summary: maintenance === undefined
      ? summary
      : `${summary}退出只会打开独立的${operation}窗口，确认${operation}前不会替换程序文件。`,
    details: shutdownActivityDetails(plan.activity),
    confirmLabel: maintenance === undefined ? "退出易辰" : "退出并打开维护窗口",
    cancelLabel: "取消",
  };
}
