const labels: Readonly<Record<string, string>> = {
  created: "已创建", queued: "排队中", running: "运行中", active: "运行中",
  waiting: "等待中", waiting_for_beichen: "等待北辰中枢（AI）", waiting_for_channel: "等待渠道",
  prepared: "已准备", preflight: "检查中", reading: "读取中", cleaning: "整理中",
  structuring: "构建结构", analyzing: "分析中", validating: "校验中",
  pause_requested: "等待暂停", paused: "已暂停", cancel_requested: "等待取消",
  cancelling: "取消中", finalizing: "收尾中", review: "待审阅", review_ready: "待审阅",
  ready_for_review: "待审阅", unsupported: "不支持此资源", source_changed: "来源已变化",
  publishing: "发布中", published: "已发布", stale: "来源已变化", cancelled: "已取消",
  succeeded: "已完成", failed: "失败", interrupted: "已中断", terminal: "已终结",
  completed: "已完成", committing: "提交中", blocked: "受阻", unknown: "状态未知",
  unavailable: "来源不可用", historical: "历史受理", current: "已受理", not_found: "尚未发现",
};

export function standardTaskStateText(state: string): string {
  return labels[state] ?? state;
}
