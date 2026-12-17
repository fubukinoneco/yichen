import type { ProjectPrivateMaterialCleanup } from "../../platform/project-plugin-receipt.js";

export function projectPluginCleanupNotice(cleanup: ProjectPrivateMaterialCleanup | undefined): string {
  if (cleanup === undefined) return "本次回执未确认项目私有副本的清理情况。";
  const details = [
    cleanup.removed > 0 ? `已移除 ${cleanup.removed} 项` : null,
    cleanup.absent > 0 ? `${cleanup.absent} 项在原位置无副本` : null,
    cleanup.retained > 0 ? `保留或未确认清理 ${cleanup.retained} 项` : null,
  ].filter(detail => detail !== null);
  return `项目私有副本：${details.join("，")}。${cleanup.retained > 0 ? "请勿重复提交原操作。" : ""}`;
}
