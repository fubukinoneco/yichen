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
): ConfirmationViewModel {
  const risk: ConfirmationRisk =
    workbenchTaskCount(plan.activity.workbench_tasks) > 0 ||
    plan.activity.workbench_tasks_has_more
      ? "destructive"
      : requiresShutdownConfirmation(plan.activity)
        ? "consequential"
        : "routine";
  return {
    binding: plan.confirmation,
    risk,
    title: "确认退出易辰",
    summary: requiresShutdownConfirmation(plan.activity)
      ? "以下任务尚未完成，退出将中断处理。"
      : "当前没有未完成任务。",
    details: shutdownActivityDetails(plan.activity),
    confirmLabel: "退出易辰",
    cancelLabel: "取消",
  };
}
