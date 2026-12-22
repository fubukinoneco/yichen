import type { BeichenRuntimeStatus } from "../../../platform/beichen-runtime.js";

export function beichenRuntimePhaseIsLoading(
  phase: BeichenRuntimeStatus["phase"],
): boolean {
  return (
    phase === "identity_transition" ||
    phase === "preparing_generation" ||
    phase === "starting_core" ||
    phase === "loading_normal" ||
    phase === "starting_repair" ||
    phase === "stopping"
  );
}

export function beichenRuntimePhaseLabel(
  phase: BeichenRuntimeStatus["phase"],
): string {
  switch (phase) {
    case "identity_transition":
      return "正在为当前登录身份加载北辰中枢设置…";
    case "preparing_generation":
      return "正在准备受保护的数据副本";
    case "starting_core":
      return "北辰中枢的核心功能正在启动";
    case "loading_normal":
      return "北辰中枢的模块正在依次加载";
    case "starting_repair":
      return "正在启动北辰安全修复模式";
    case "stopping":
      return "北辰中枢正在停止";
    case "normal_ready":
      return "北辰中枢已就绪";
    case "repair_ready":
      return "北辰安全修复模式已就绪";
    case "failed":
      return "北辰中枢启动失败";
    case "inactive":
      return "北辰中枢尚未启动";
  }
}

export function beichenRuntimeFailureMessage(
  status: BeichenRuntimeStatus,
): string {
  if (status.phase === "inactive") return "北辰中枢尚未启动";
  return "北辰中枢未能完成启动";
}
